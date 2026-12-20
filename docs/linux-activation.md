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
- Production pairing handoff or new administration, grant or ACL interfaces.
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
