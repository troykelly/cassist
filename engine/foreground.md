# Linux and macOS supervised foreground process

This is a development integration boundary for [#29](https://github.com/troykelly/cassist/issues/29), not an installer or enrollment mechanism. The binary has no interactive mode or environment configuration, and this process takes no arguments except the exact Linux mode selector below. It has no default catalogue, discovery, provider registration, telemetry or playback. Outside Linux and macOS it exits unsupported. Both platforms reuse [LocalService](lan-service.md). The base profile has no catalogue; an explicit Linux-only proof profile adds scoped provider browse, never sessions or diagnostics. A separate Linux-only mode, selected by the sole argument `--foreground-local-wave-read`, serves one [local WAVE metadata snapshot](../docs/local-wave-metadata.md). Only the matching supervisor mode starts it.

## Trust and lifetime

Only an already-authenticated, operator-authorized supervisor may start the child. Linux takes two distinct private anonymous pipes as stdin (request reader) and stdout (reply writer). macOS takes the child endpoint of a private connected, unnamed Unix stream socketpair on stdin, for both requests and replies; stdout and stderr are not used for the protocol. These checks constrain the descriptor shape; they cannot prove how the socket was created, who holds the other endpoint, or whether either endpoint was duplicated. The inherited capability is not proof of a person's identity or authority. During launch the supervisor must prevent unrelated readers/writers, close all spare endpoints, prevent descriptor inheritance by other processes and keep the protocol out of log collection. It must protect provisioning and authenticate the complete grant envelope independently of the LAN service before delivering it to an authorized client. This increment does not implement that supervisor, `launchd` integration, or manual setup. Discovery, the peer certificate alone and public TLS trust cannot authenticate the handoff. Supervisor policy should keep process memory, dumps and the IPC endpoints private; no guarantee is made against a compromised supervisor or host.

The child drops malformed provisioning before opening a listener. `LocalService` validates the local bind scope, canonical origin, leaf validity/name, and private key before binding. It owns exactly one TLS-only dedicated listener; the child does not open an administration socket. No provisioned values, raw errors, or panic payloads go to stderr. Grant ownership and token lifetime remain in the current engine process; restart, detected IPC loss and shutdown discard all grants, recovery receipts and bearers, including with the same TLS identity. There is no fallback transport or automatic re-pairing.

Cloned descriptors are RAII owned and nonblocking. Linux procfs must be present to distinguish anonymous pipes from path-based FIFOs; loss of the last reply reader also independently retires the service. On macOS a full peer close or request-write shutdown is observed as request EOF. A supervisor closing only its reply-read direction may not be noticed while the child is idle; the supervisor should close the full peer to stop the child. There is no maintenance poll on the private channels while idle. EOF at a command boundary or explicit shutdown cancels and joins the service. A failure, incomplete frame, or reply deadline also drops the service. The idle child cannot detect an uncooperative supervisor that holds its endpoints open without sending commands. No hard real-time or OS/process-failure guarantee. No kernel/crypto-internal wipe guarantee; application bootstrap (including partial reads), moved private key and grant serialization/reply buffers are zeroized best-effort on retirement.

The foreground also observes a sticky, event-driven terminal notification from
its owned LAN worker on both platforms. Unexpected worker termination cancels
the entire private command exchange, including blocked readiness or grant
replies, before joining the worker and exiting unsuccessfully. An explicit
owner stop remains successful only after service cleanup succeeds. The ready
frame is a point-in-time acknowledgement, not proof of future service health;
the supervisor must still observe exact child termination. Each nonblocking
private write is ordered against closing release at worker teardown entry;
the terminal notification follows runtime cleanup. A write admitted
before closure cannot be undone, and a stream may contain a partial prior
frame. The supervisor must require a complete frame and handle subsequent exit.
This detects terminal workers, not a live worker that never returns. No
automatic restart, replacement grant, new diagnostics or private protocol
is introduced.

## Internal private framing

Apart from that mode selector, the child expects no arguments. It reads no configuration from the environment or filesystem. All messages use a two-byte unsigned big-endian length, counting the nonempty payload only. Frames are serialized one request at a time. Read and validate the complete reply before sending another request or using an envelope. Linux writes each reply atomically; a macOS stream can deliver a partial reply before shutdown. Never use an incomplete envelope or retry a command automatically on the same stream. The two-second limits cover receipt of the complete startup frame, the remainder of a command after its first byte, and writing each reply, separately. A malformed frame causes an exit without a diagnostic or resynchronization.

1. The v1 boot payload starts with `01` then four nonempty fields, each prefixed by a two-byte big-endian byte count: UTF-8 literal socket address with nonzero port (128 B), canonical HTTPS origin (267 B), leaf DER (8 KiB), PKCS#8 private-key DER (8 KiB). The v1 payload limit is 17 KiB. Linux also accepts the separately scoped v2 profile below. No trailing fields. Successful start returns `80`. The local-wave-read mode accepts only version `03`: the same four fields and payload limit, then exactly 14 bytes holding big-endian channel count (2 B), sample rate in Hz (4 B) and frame count (8 B). It returns `90`. No other mode accepts version `03`.
2. `01` issues a `Read` grant with empty v1 resource ACLs or the single immutable library account in v2. No command accepts control scope or resource IDs. On success reply `81`, the 22-byte opaque grant revocation ID, and the unmodified v1 JSON envelope; `ff` means grant unavailable. The response is not an admin API for Android or Home Assistant and must never be persisted or logged. The local-wave-read mode refuses `01`. It accepts `05` once per process instead, and replies `91` with the same ID and envelope layout, or `ff`. That `Read` grant covers only the configured metadata snapshot. A second `05` is a protocol error and ends the child, even after `ff`.
3. `02` plus the 22-byte grant revocation ID or `03` plus the 22-byte controller ID revokes that object through the existing authority. Reply `82` and one byte (`00` absent, `01` revoked). The local-wave-read mode accepts `02` but not `03`.
4. `04` requests shutdown; no reply. The parent waits for exit. The child exits `0` for clean shutdown or boundary EOF (including Linux reply reader loss), `1` for startup/protocol/I/O failure. If close races a partial request the process can report either transport outcome; no additional command is accepted.

## Evidence and remaining work

### Private Linux v2 browse proof

A trusted supervisor may explicitly supply version `02` on anonymous pipes.
In addition to the four v1 fields it must supply exactly these five length-prefixed
fields: canonical HTTPS Audiobookshelf origin with no path or query (267 B),
one preapproved literal upstream IP (45 B), one trust anchor DER (8 KiB), a
provisioned ABS bearer (2041 B), and one ABS root identifier (128 B). The v2
payload limit is 27 KiB. The child validates and constructs the entire immutable
scope before bind. Invalid input cannot activate the v1 profile. macOS does
not accept v2. No credentials or profile fields go through argv, environment,
configuration files or diagnostics. The inherited pipe is not approval: a
launch authority must separately authenticate and approve the whole profile,
credential provenance and recipient of each paired grant.

The proof adds read-only WSS catalogue operations for one account and root.
There is no session, control, playback, generic proxy, upstream lookup on boot
or idle refresh. The write-capable provider client is private infrastructure and
no remote command may invoke it to mutate provider state. ABS library enumeration
may return other roots to the engine **before** the explicit local scope filters
them. Local filtering is not an upstream authorization boundary. Before any
real provider use, qualify an upstream read-only credential with demonstrated
permissions restricted to the approved root; if unavailable, remain disabled.
The Rust proof pairs and browses a synthetic pinned TLS upstream through the
actual Linux child; it does not qualify real provider permissions, Android, a
v2 supervisor/installer, deployment or enrollment.

### Private Linux launch consumer

The [private v1 activation manifest](../docs/linux-activation.md) can supply
the public profile fields to this consumer. It does not select an executable,
discover credentials, establish provenance, or install a service.

The engine library also contains a private, **uninstalled** supervisor launch
consumer. An independently authenticated and authorized embedding supervisor
must provide the entire coherent immutable launch profile (approved installed
absolute executable, local address, origin, leaf and expected SPKI) and a
connected, exclusively owned, one-shot protected credential stream. Neither a pathname nor a
socket or UID authenticates a profile, executable or provider. Deployment must
protect the normal executable and all directory/loader resolution against
replacement. The consumer does not implement that trusted deployment policy.
Without an authorized profile and provider there is no launch or fallback.

The consumer verifies the expected leaf SPKI, reads at most 8 KiB plus one
overflow sentinel before EOF within one two-second deadline, and closes the
provider in both directions before spawning the existing executable. Early
failure and cancellation also shut down the connection, even if a transient
descriptor reference survives. PKCS#8 bytes are transferred
only in the existing boot frame (zeroizing read and write buffers), never by
argv, environment, persistent file or log. The child still independently
validates the entire TLS identity before binding. The parent requires the
exact framed acknowledgement under a bounded startup deadline and owns and
reaps the exact child on failure, cancellation or drop. Orderly shutdown uses
EOF. The bootstrap takes no new command or capability and performs no grant
delivery; the child remains read-only.

Credential delivery does not qualify durable key protection. Linux may use a
separately authorized OS credential manager or private local broker; TPM2 is
optional and host-key encryption alone is not theft-of-medium protection.
No provider is selected here and no runtime secret source exists by default.
Strict non-exportable key policies require a future signing-handle interface,
because the current child accepts transient raw PKCS#8. macOS daemon Keychain
integration, boot unlocking, restore and enrollment remain separate. The
Linux fixture uses an anonymous socketpair with synthetic credentials and
the real cargo-built executable; it proves the bounded consumer contract,
pinned TLS across restart and invalidation of old grants and bearers, not
OS provider authorization, protection, operational bootstrap or activation.

The synthetic parent launches the real cargo-built binary over private pipes on Linux and a socketpair in the native macOS test suite. Linux additionally exercises the macOS adapter in a test-only subprocess; the production Linux binary has no socketpair mode. The fixtures reuse the Rust pinned HTTPS/WSS clients. The boundary does not establish a product installer, cross-device enrollment, physical-device or dual-architecture native runtime qualification, playback or Home Assistant sensor availability. Linux/macOS binaries, Linux archives/images and HA delivery inventory remain **planned** until the exact release, update/recovery and physical-device gates are satisfied. Pairing integration and an ownership/receipt bridge for resolved playback remain separate work.
