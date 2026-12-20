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

From the repository root, use `python3 -B -m release.ha_app --version <CalVer>
--commit <full-clean-HEAD> --output <absolute-new-directory>`. The output must
be outside this checkout and under an existing caller-owned mode-0700 directory
with no symlink components. The exporter will not overwrite anything. It only
writes fixed generated metadata; it reads no source payloads or credentials,
makes no network requests, and reserves no release version. Compare the two
metadata digests against the private receipt to detect incomplete or changed
output. A failed export may leave an incomplete private directory; it is not a
candidate without a complete matching receipt. Do not publish, install or point
Home Assistant at this tree.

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
