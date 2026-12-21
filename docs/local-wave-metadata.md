# Decision · One local WAVE metadata snapshot

This Linux-only standalone slice exposes technical metadata for **one**
administrator-delegated immutable PCM16 WAVE asset to a separately approved
account-free LAN Read recipient. It is not a library, upload, file picker,
provider account, playback source, Android feature, installed service manager,
or release qualification. There is no HA, macOS, cloud, or Control fallback.

## Trusted launch and separate disclosure

An independently authorised local manager launches the protected engine in
`--supervise-local-wave-read <activation-manifest>` mode. The existing protected
CASL activation context supplies the exact executable, address, origin, leaf and
pin. The manager uses the unnamed private duplex socket on fd 0 for key delivery
and custody. It delegates one **read-only, sealed** regular backing on fd 1.
Neither choosing the mode nor supplying these descriptors proves caller
identity or authorises grant issuance. Protect the executable, public manifest,
parent directories, device namespace and custody endpoint outside the engine.

The supervisor checks inherited descriptors before starting the runtime. It
duplicates fd 1 with CLOEXEC and replaces the original and inherited fd 2 with
the validated Linux null device using safe descriptor APIs. On failure it exits before spawn,
without printing or writing to the input. Require actual `O_RDONLY` (not
`O_PATH`), regular backing, and kernel-enforced `F_SEAL_WRITE`, `F_SEAL_GROW`
and `F_SEAL_SHRINK`. The manager supplies a suitably sealed memfd; verification
relies on seal semantics, not a filename or proof of `memfd_create` provenance.
Reject mutable or ordinary files without the seals, and files larger than 128
MiB. A Linux `SealedLocalWave` intake owns and checks the exact file, then
enforces the caller's explicit extent cap before positional parsing. It cannot
be constructed from an already parsed ordinary WAVE or converted back into an
unchecked owner. This is a stability boundary, not an authorization grant.
The same checked intake may be used by a separately authorized engine-local
consumer, which must enforce its own format, resource and authority constraints.
This metadata profile continues to drop the source before runtime creation.
Parse once using the existing positional WAVE reader (at most 1,024 chunk
headers; no sample reads or runtime copy), accepting nonempty mono/stereo PCM16
with a positive sample rate no greater than 192 kHz. Drop the file before
creating the runtime or spawning the child. The only surviving asset data are
channel count, sample rate and frame count. There is no scan, path, embedded tag,
inode identity, retained FD, queued sample, filesystem read per query, or decoder.

Reuse the Linux foreground request/reply pipes and exact supervised child
lifetime, not the old EOF bootstrap or the HA provider branch. An internal
explicit child mode accepts only the local-wave bootstrap version with the closed
scalar tuple. It validates the tuple before binding and emits a profile-specific
ACK. No manager socket alias or source descriptor is passed to the child. No
new FD ancillary transport, extra inherited descriptors or filesystem media
opening is permitted. Child pipes, the private manager socket, time limits,
revoke, signal/cancellation handling and reaping retain the custody boundary.
The internal mode is protected by the trusted executable and launch context;
pipe shape alone is not provenance or kernel attestation.

The separate manager profile uses a distinct credential-frame version and
ready/issue discriminators: after the exact child ACK, the manager may issue
**one** Read grant only by an explicit custody request with the current fresh
challenge, after separately authorising the exact recipient. The grant carries
only the dedicated singleton metadata right, with normal Read pairing and
engine/credential lifetime rules. It is not a Control, library, or session
grant. The manager transports the resulting pairing envelope only to that
recipient over its independently trusted channel: the custody challenge does
not itself authenticate a LAN recipient, and the grant is a short-lived bearer
secret. Startup/ready never issues a grant; there is no retry or fallback to a
legacy scope. Revocation uses the retained exact grant ID, then retires the
child. Peer closure, malformed input or ambiguous completion retires the child
without relying on further cooperation. There is no hot replacement; a new
asset requires a new service lifetime and separate explicit grant.

The private manager socket frames each payload with a two-byte big-endian
length. Protocol discriminators below are hexadecimal:

| Direction | Payload |
| --- | --- |
| Manager → supervisor | `03` followed by the one PKCS#8 field |
| Supervisor → manager | `90` followed by the 32-byte ready challenge |
| Manager → supervisor | `05` followed by the ready challenge, to issue once |
| Supervisor → manager | `91`, unchanged Read pairing envelope, and 32-byte next challenge |
| Manager → supervisor | `02` followed by the next challenge, to revoke |
| Supervisor → manager | `82 01` only after exact revoke and child retirement |
| Manager → supervisor | `04` followed by the current challenge, to stop |

Do not send an old credential or issue opcode. Do not pipeline frames or rely on
EOF to delimit the key. Read the final 32 bytes of an issue reply as its next
challenge, not as any part of the opaque pairing envelope.

## Direct WSS only

Use the existing pinned `/v1/app` connection and the independent
[local-wave v1 binding](../api/app-wire/local-wave.md). Negotiated extension
syntax is not an availability or permission signal. The sole empty request
selects the instance's exact singleton; no alias is transmitted. Recheck
the live connection, instance and exact metadata right for both handling and
release, including writes and flush. Unconfigured and invisible snapshots
are indistinguishable. The base v1 capability and envelope remain unchanged.
No asset identity, URI, filename, bytes, or ordinary provider fields are returned.

## Qualification limits

Exercise exact descriptor roles, retirement before spawn, wrong mode and
extra descriptors, missing seals, invalid modes, oversize/malformed/empty WAVE,
nonzero starting offset, and manager EOF before and after explicit issuance.
Verify version/ACK mismatch, exact envelope delivery and reaping, legacy mode
isolation, strict extension negotiation and wire shapes, ordinary Read/Control
denial, and revoke or timeout before response release. Use synthetic assets.
This path has fixed retained state and no render work, PCM traffic, remote
hops, periodic polling, or source I/O during requests. It does not exercise the
Audio MVP playback, hardware, timing or broadcast gates and does not close them.
