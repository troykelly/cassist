# ADR · Inactive Linux engine activation input

**Status:** Accepted for the private input boundary only. No installer, unit,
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

## Explicitly deferred

- Trusted manager installation, an automated identity initializer, OS credential
  acquisition, any on-disk state and profile source, activation policy and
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
runs the existing synthetic activation/restart fixture against the exact
post-link-inspected release executable, not a substituted test build. It uses
loopback and private pipes without relying on egress (the hosted runner is not
a network sandbox). It adds no startup interface, installer, host permission,
publication authority or ARM64 runtime evidence.
