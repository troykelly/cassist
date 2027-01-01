# Private Home Assistant app metadata candidate

Cassist does not yet have an installable Home Assistant app. The metadata
exporter produces a private layout candidate with `repository.json`,
`cassist/config.json`, and a `candidate.json` receipt. JSON is supported by the
Home Assistant [repository guide](https://contributors.home-assistant.io/apps/guides/repository/)
and [app configuration reference](https://contributors.home-assistant.io/apps/reference/configuration/).
The app slug is `cassist`; the architectures are `amd64` and `aarch64` (OCI
`linux/amd64` and `linux/arm64`). The version comes from the shared estate
CalVer parser and OCI tag mapper because the HA version string also selects an
image tag. This checks metadata, not Supervisor update ordering.

From a trusted, exclusively owned checkout, use `python3 -B -m release.ha_app --version <CalVer>
--commit <full-clean-HEAD> --output <absolute-new-directory>`. The output must
be outside this checkout and under an existing caller-owned mode-0700 directory
with no symlink components. The exporter will not overwrite anything. It only
writes fixed generated metadata; it reads no source payloads or credentials,
makes no network requests, and reserves no release version. The clean HEAD
check includes untracked files even when the Git configuration hides them, but
does not attest the running exporter or host. Comparing metadata digests with
the same-tree receipt detects accidental incomplete or changed files, not
substituted receipts/content or extra entries. A future consumer needs an
independently pinned receipt, exact schema/tree verification and trusted source
identity. A failed export may leave an incomplete private directory; do not
consume it. Do not publish, install or point Home Assistant at this tree.

Manual boot is not an installation block; leaving out the build recipe and
keeping the candidate out of Supervisor make this a metadata-only exercise.
The candidate contains no image reference, build recipe, binary, launcher,
network ports, ingress, privileges or API grants. Those require the real
supervisor launcher contract and HA-specific lifecycle/ownership review first.
Home Assistant's app token is not engine-owner or end-user authorization.
Future qualification includes persistent identity and restore handling in
[`/data`](https://contributors.home-assistant.io/apps/reference/environment/),
least-privilege network and multicast decisions, official image builds on both
architectures, Supervisor start/stop, update/rollback, and backup/restore on
real HAOS. The [estate release policy](../../../docs/releases.md) still requires
distribution rights and qualified delivery/verification/recovery; this exporter
changes none of those statuses and does not affect the separate integration.

The offline contract tests are `python3 -B -m unittest -v release.test_ha_app`.
They exercise metadata layout and output safety, not Supervisor behavior.

## Private OCI lifecycle fixture

On native Linux ARM64, the optional fixture uses existing build outputs and a
trusted local Docker daemon. Both executables must come from the same native
build of this checkout. Use a pinned, already-local Linux ARM64 image with
`/usr/bin/python3`, compatible runtime libraries, writable `/tmp` and no volumes.

```sh
python3 -B home-assistant/apps/cassist/oci_lifecycle.py \
  --socket /absolute/docker.sock --image "$LOCAL_ARM64_IMAGE_ID" \
  --test-binary /absolute/lan_service-test --engine /absolute/cassist-engine
```

In this mode the runner copies only the two executables into a stopped container. It builds
and pulls nothing. The test uses synthetic credentials and isolated loopback.
It checks engine activation and shutdown inside the container, not HA Supervisor
behavior, container stop delivery, image distribution or persistent identity.

### Engine PID 1 stop fixture

Use `--pid1-stop` in place of `--test-binary …` with the same `--engine`, socket
and image arguments. The pinned local image must provide Python `cryptography`
for `/usr/bin/python3 -IB` or, if that module is absent, `/usr/bin/openssl`.
Nothing is installed. The fallback uses four commands under one three-second
deadline to make a fresh P-256 loopback leaf (one-day validity), PKCS#8 key and
public key for the SHA-256 SPKI pin. Private bytes travel only through memory
and pipes. On fallback failure the launcher emits a fixed marker. The runner
checks only the exited container's last log line after a probe failure, without
displaying image logs. Unavailable logs leave the probe error intact.

The runner stages only the engine and the fixture script. It does not use a
container init shim, enable networking or mount host paths. The fixture creates
an ephemeral loopback identity,
passes the key over an unnamed Unix socket (not a file), and replaces itself with
the engine's `--supervise` process by `exec`.

The probe checks `/proc/1/exe` and verifies the exact synthetic leaf over loopback
TLS before the host runner asks the runtime to deliver SIGTERM. Explicit signal
delivery must succeed against a running container; an exit receipt and inspection
must both report zero within the bounded stop check. Forced removal is cleanup,
not evidence. This tests OCI signal delivery, not Docker's `stop` escalation policy,
Home Assistant Supervisor, persistence, multicast or distribution.

Use `--pid1-restart` instead of `--pid1-stop` to repeat that check once in the
same container. The runtime's automatic restart policy stays off. Only a clean
first exit permits a second start. The disposable writable layer retains the
first public fixture files, so the second launch prepares a separate private
directory under `/tmp`. Each probe checks its own launch's leaf after PID 1
has replaced the launcher. The runner rejects a repeated leaf digest. This is
a new synthetic identity, **not** a test of identity recovery or HAOS upgrades.
Each cycle has its own eight-second readiness check (12-second outer exec
timeout) and six-second stop check including final exit inspection. Creation,
start, and cleanup have separate command timeouts. No additional image, mount,
privilege or runtime dependency is needed.

The stop check and its failure paths can be exercised without Docker with
`python3 -B -m unittest discover -s home-assistant/apps/cassist -p test_oci_lifecycle.py`.
