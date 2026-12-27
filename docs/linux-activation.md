# ADR · Private Linux engine activation

**Status:** Private input, offline profile preparation and Linux execution only. No installer, unit,
manager integration, or host activation is supplied by this increment.

A future Linux deployment may use a systemd system service only after the
operator has authorized the installation and the product has approved the
manager, credential source and protection policy. The authenticated embedding
supervisor must supply the approved absolute executable and the corresponding
public manifest and one-shot private credential input. Their provenance and the
protection of the executable, directory and loader resolution are external
requirements: parsing the manifest, checking ownership or path syntax, or
receiving a connected stream does not authenticate a caller or attest a host.

## Public manifest v1

The record contains the ASCII magic `CASL`, a one-byte version (`1`), then
three fields with unsigned 16-bit big-endian byte lengths. The fields are
nonempty: numeric UTF-8 socket address (maximum 128 bytes, nonzero port), UTF-8
HTTPS origin (267 bytes), and DER leaf certificate (8192 bytes). Exactly 32 bytes
of expected SHA-256 SPKI fingerprint follow, with no padding or trailing bytes.
Lengths and total size are checked, and the decoder borrows the public bytes.
The executable, private key and any policy or authority are deliberately absent.
This fixed envelope follows the field framing of the existing foreground
bootstrap; it avoids a separate JSON/DER encoding or allocation and leaves the
existing child protocol unchanged. It adds no cryptography. The version controls
this private ABI; no discovery, legacy version guessing, or fallback applies.

The separately authorized input is an exclusively owned, connected one-shot
stream supplying one bounded PKCS#8 key terminated by EOF. A credential input
is retired on invalid manifest, rejection or cancellation, including when a
duplicate descriptor survives. The existing supervisor checks the public pin,
bounds and zeroizes the key read, then sends the existing pipe bootstrap. The
foreground child validates identity, origin, key match and listener before
acknowledging. The supervisor requires the exact acknowledgement and owns child
shutdown/reaping. No key, grant, or credential is printed or put in the child
arguments, environment or a persistent file by this boundary.

## Offline preparation

An authorized staging caller may run the Linux executable with exactly
`--prepare-activation <socket-address> <https-origin> <absolute-leaf.der> <pin>`.
The listener address must use the canonical numeric socket spelling, with a
nonzero port. The HTTPS origin must use the existing LAN origin rules, and
the pin must be the independently supplied canonical 43-character unpadded
base64url encoding of the 32-byte SPKI fingerprint. The public DER leaf is
read once from a bounded regular file; a symlink at the leaf is refused.
The caller still protects the ancestors and file contents.

Preparation checks the same public listener/origin and certificate rules as
the LAN service, including SAN, exact DER and ordered validity dates. It does
not read the wall clock, check live reachability, resolve a DNS host, select
or bind an interface, access a credential provider, or read a private key.
Activation independently verifies current validity and key match and binds
the exact numeric address. The address is not a named interface policy.

On success stdout contains only deterministic CASL v1 bytes. Validation
refusal returns nonzero without output. Failure writing stdout can leave a
partial record; the staging caller accepts only successful exit and a
complete, validated record before publishing it atomically in its protected
directory. This mode does not write, replace, install or launch anything.

## Linux process contract

An independently authorized caller executes the protected absolute
`cassist-engine` with exactly `--supervise /absolute/protected/profile.casl`.
The caller must protect all path ancestors, the public manifest, the executable,
the loader, the execution environment and the procfs mount. The manifest is
opened once, must be a bounded regular file and may not be a symlink at its
leaf. The supervisor never selects a profile or accepts an executable in it.
It starts the same running image via `/proc/self/exe` with a clean environment,
no arguments and only the existing child bootstrap pipes. Argument-free
foreground mode remains unchanged; macOS does not accept `--supervise`.

The caller supplies only descriptors 0, 1 and 2 and leaves SIGINT, SIGTERM and
SIGCHLD unblocked. The adapter checks the descriptors presented at entry;
it cannot attest the caller's pre-exec state. Descriptor 0 is the exclusive connected endpoint of an
unnamed Unix stream socket pair. The provider writes one 1–8192-byte PKCS#8
key and shuts down its write half; the reader makes a single bounded read to
EOF with a two-second deadline and retires the connection in both directions.
The child does not inherit the endpoint. No key path, environment variable,
terminal input, provider detection, grant, or readiness protocol exists.

The authorized caller may use a separate pinned TLS connection as a startup
probe. Internally, an exact child acknowledgement is required before steady
supervision. With handlers installed, SIGTERM or SIGINT cancels startup or closes
the request pipe, keeps the reply pipe open for graceful shutdown and reaps the
exact child. A signal does not interrupt the synchronous profile read or spawn;
the supervisor checks stop before provisioning the child after spawn.
After two seconds without graceful exit, the supervisor kills and reaps it
and reports failure. Unexpected child exit is failure even with exit status
zero. There is no steady-state timer, polling, watchdog or automatic restart.
If the supervisor dies abruptly, the child sees the private pipe peer loss;
this is not a guarantee against kernel stalls. The external manager remains
responsible for bounded containment and for signaling the supervisor, rather
than just exiting after the one-shot credential handoff.

A service manager must send the stop signal to the supervisor process only.
Under systemd that means `KillMode=mixed`, with a stop timeout longer than the
two-second graceful bound. The default, `KillMode=control-group`, also signals
the child. The child has no signal handler, so it dies before the supervisor
can stop it and a clean stop can be reported as a failure.

## Proposed opt-in local Read custody boundary

**Decision pending independent security, process-lifetime and release-policy
review.** This is a separate private Linux execution profile, not an enrollment
or activation mechanism. `--supervise /absolute/protected/profile.casl` and its
EOF-terminated credential input remain unchanged. The only proposed additional
invocation is `--supervise-read-custody /absolute/protected/profile.casl`.
CASL v1 remains public and conveys no authority.

The trusted embedding manager must already have authenticated and obtained
operator authorization for **both** launch with the exact TLS identity and
local Read grant custody for that owner. Launch/key custody does not imply
grant custody. The manager must separately authorize an explicit grant request
after startup; no request is inferred from provisioning, readiness, a command
line, UID, or descriptor shape. The mode is a capability boundary for that
already-authorized manager, not a way to authenticate a person, authorize another
process, discover a credential provider, or infer cross-host approval.

Use the same protected executable, profile, loader, environment and procfs
requirements as the existing Linux process contract. An exclusive connected
unnamed AF_UNIX stream socketpair endpoint is inherited on fd 0, with no other
descriptors beyond 0, 1 and 2. The supervisor duplicates it with CLOEXEC and
makes it nonblocking, never passes it to the child, and shuts the connection
down in both directions on retirement. The manager uses the opposite endpoint
exclusively, with no aliases, unrelated readers/writers, inherited copies,
brokered forwarding or half-close of a live custody channel. Protect process
memory, crash dumps and endpoints; this is not protection against a compromised
host or a noncooperating same-UID process. There is no new listener, filesystem
socket, key file, stdout protocol, environment or argv credential transport.

### Private custody protocol v1

All frames on this full-duplex stream use a nonzero two-byte big-endian payload
length. Startup payload is version byte `1` followed by exactly 1–8192 bytes
of PKCS#8; unlike legacy, it is not EOF-terminated. No other version, optional
fields or fallback. The supervisor checks the independently supplied CASL pin,
uses the existing bounded zeroizing bootstrap to start its own exact executable
with the existing child pipes, and requires the exact child ACK before responding
to the manager. No grant exists merely because readiness succeeded.

Ready payload is `80` (hexadecimal byte) and 32 fresh unpredictable challenge
bytes generated only after the child ACK. The manager must receive and validate
the complete ready frame before making its separately authorized request.
The only request is `01` plus that exact challenge to issue once, or `04` plus
the challenge to stop without issuance. The unpredictable post-ACK challenge
prevents a complete request formed before the challenge from being accepted
except by guessing it. Reject bytes observed during forbidden phases, and
reject a wrong or missing challenge, wrong length, unknown opcode or partial
frame. The stream cannot attest when unobserved prefixes were sent, that the
manager read the entire prior frame, or the operator's identity or approval.
The challenge is freshness and correlation only. Randomness failure or reuse
is fatal. Never log a challenge or accept a client-supplied substitute. The
manager may neither pipeline requests nor accept a partial reply as success.

On issue, the supervisor sends the existing child `01` (Read, empty ACL,
no library, session, Control, administrative or playback privilege), accepts
only the exact successful `81` grant reply shape and retains its canonical
22-byte revocation ID privately. Before releasing any envelope bytes, validate
the complete closed v1 envelope: exactly the known fields with no duplicates,
version integer `1`, canonical grant encoding, exact provisioned origin and
exact independently provisioned SPKI pin. Refuse trailing data; do not rewrite
the envelope. The manager reply is `81`, the unchanged nonempty envelope
(maximum 1024 bytes), then a fresh unpredictable 32-byte challenge. The
diagnostic checks the whole envelope against its approved identity. Any later
downstream handoff would have to independently authenticate the whole envelope
to its recipient; this profile defines no such handoff. Do not
expose the ID or accept a target ID from the manager. All partial reads, copies
and serialization buffers containing key or grant material are zeroized
best-effort on retirement. Never print or attach a backend error to logs.

There is no grant pool, default grant, reissue, automatic retry, forwarded raw
command, new ACL or controller administration. After issue the only requests
are `02` plus the latest challenge (revoke that exact retained grant/current
controller) and `04` plus the challenge (stop). On revoke use the existing
child `02` scoped to the retained ID; only exact positive `82 01` confirms
revocation. Reap the exact child successfully before sending terminal `82 01`
to the still-live manager, then close the channel. A negative, malformed or
ambiguous response or failed retirement triggers complete containment without
a success reply. Stop retires the child and closes the channel without a grant
reply. A full reply is required to acknowledge issue or revoke; clean EOF and
successful wait for the exact supervisor are required before treating normal
teardown as complete. Any uncertainty requires closure and direct containment,
not another request or interpreting EOF as positive revocation.

### Lifetime and evidence

Use absolute two-second deadlines for each bounded startup read, child
bootstrap/ACK, active control-frame completion, child request/reply and manager
reply. An idle live peer may wait without a periodic poll; full peer closure
or request EOF must be detected even while idle and while awaiting child work.
One serialized reader owns frame bytes; a readiness check does not consume
them. At a service turn, observable full closure or peer write-half closure
takes priority over buffered input or a success reply, including a fully valid
queued request with hangup. Reject observed input during startup and response
phases rather than processing it as a next request. A close can still race the
final write. A peer that retains an endpoint or a duplicate cannot be assumed gone; the
manager must close the entire peer on retirement. Signals, unexpected child
exit, manager loss, or any invalid/ambiguous transaction cancel the operation,
close the child's request pipe and keep its reply pipe until graceful exit,
then kill/reap the exact child after the existing two-second stop bound if
needed. Drop on cancellation or unwind instead closes both pipes and kills and
reaps the exact child; it does not promise graceful shutdown. No successful
credential reply is produced from an ambiguous child response. A partial or
unacknowledged transfer may already have exposed bytes, so fail closed by
retiring the whole grant authority, including any already redeemed bearer.
Do not wait on manager acknowledgement for teardown. Synchronous protected
profile reads, spawn, kernel stalls and abrupt supervisor death retain the
existing external containment requirements; this is not a hard real-time
or hardware-wipe guarantee.

The smallest intended use is a trusted same-host local owner diagnostic that
consumes the protected envelope and uses the existing pinned LAN client to
read capabilities; it is not a protected storage provider or a product UI.
Require real Linux executable tests with synthetic identity and protected
socketpair: readiness alone must not issue; observed early prefixes, complete
prequeued requests, wrong or missing challenges, partial input and wrong
descriptor topology must refuse without a grant; a valid queued request with
a peer write-half close must retire without issue; an explicit one-shot Read issue must
redeem and read on the real enabled TLS listener with Control denied; revoke
must invalidate both unredeemed and redeemed grants in separate runs; idle and
mid-operation channel loss, signals and abnormal child exit must retire the
child and release the listener; restart requires fresh launch and explicit
custody, with previous authority refused despite the same TLS identity.
Test the legacy mode separately. Assert no stdout/stderr credential or reply
leak and bound test processes. The local executable fixture is not same-job
post-link proof. A later distributable-mode claim requires same-job observations
of this mode on the exact post-link release executable and the full release
inventory and authority gates. No real manager,
Pi/ARM64 runtime, storage, HA enrollment, playback, release or deployment
claim follows from this private boundary.

## Explicitly deferred

- Trusted manager installation, an automated identity initializer, OS credential
  acquisition, persistent identity state and authorized profile publication, activation policy and
  release qualification. The boundary does not select or probe any key store.
  A service-manager credential file is not this connected input, and accepting
  one requires separately designed trusted integration. No daemon activation
  follows from installing or compiling this code. Non-systemd Linux, macOS and
  container or appliance supervision need independent qualification.
- An approved encrypted-at-rest, restore and rotation policy, including what
  happens on machines without TPM support. No null-key, plaintext-file or
  weaker-policy fallback is designed here; transient PKCS#8 is not a
  non-exportable signing handle. Identity continuity across offline restarts
  needs the same coherently provisioned key and public pin, a valid certificate
  and a usable wall clock. Unrestorable credentials or changed pins require an
  explicitly authorized recovery/reenrollment path, not pin replacement on
  first use. Grants and bearers remain process-local and expire on restart.
- Production pairing handoff or new public administration, grant or ACL interfaces.
  The proposed private Read custody mode is not a production handoff policy.
  An approved launch profile is not approval to give a controller credentials.

See the [foreground contract](../engine/foreground.md) and the [release
policy](releases.md). The tests use synthetic credentials and the real Linux
child, not an actual system manager, installer, or machine credential source.

The [native Linux x64 CI proof](../release/rights/README.md#same-job-post-link-observations)
runs the activation/restart fixture and the real supervisor mode against the
exact post-link-inspected release executable, not a substituted test build.
It checks external pinned TLS across restarts and observes listener release
after orderly stop and abrupt supervisor death. It uses loopback and private
pipes without relying on egress (the hosted runner is not a network sandbox).
It supplies no installer, host permission, publication authority or ARM64
runtime evidence.
