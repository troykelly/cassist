# Local client test dependencies

[`requirements-client.txt`](requirements-client.txt) is input to backend test
environments, not a release dependency lock. What Home Assistant installs is in
[`manifest.json`](manifest.json), see [below](#what-home-assistant-installs).
This change does not bundle or redistribute any dependency.

| Direct import | Reviewed version | Upstream licence | Purpose |
| --- | --- | --- | --- |
| [`asn1crypto`](https://pypi.org/project/asn1crypto/1.5.1/) | 1.5.1 | MIT | Access the typed X.509 SPKI field for original DER pinning. |
| [`cryptography`](https://pypi.org/project/cryptography/50.0.2/) | 50.0.2 on stable Core, [50.0.1](https://pypi.org/project/cryptography/50.0.1/) on the plugin's Core | Apache-2.0 OR BSD-3-Clause | Parse and check the X.509 peer certificate. |
| [`h11`](https://pypi.org/project/h11/0.16.0/) | 0.16.0 | MIT | Parse the bounded bootstrap response and validate WebSocket Upgrade headers. |
| [`idna`](https://pypi.org/project/idna/3.22/) | 3.22 | BSD-3-Clause | Validate canonical IDNA2008 A-labels. |
| [`wsproto`](https://pypi.org/project/wsproto/1.3.2/) | 1.3.2 | MIT | Handle the WebSocket handshake and frame state without owning the TLS stream. |

## What Home Assistant installs

The manifest lists only what Core does not bring itself. These packages go into the
owner's Home Assistant, where other integrations use them too.

| Package | Manifest | Reason |
| --- | --- | --- |
| `asn1crypto` | `==1.5.1` | Reads the certificate that proves the player, so only the reviewed version |
| `h11` | `>=0.16.0,<0.17` | Core constrains it to 0.16.0. A range does not get in the way of a later fix |
| `idna` | `>=3.22,<4` | Many packages share it, so it is not tied to one version |
| `wsproto` | `==1.3.2` | Reads untrusted frames, so only the reviewed version |
| `cryptography` | Not listed | Part of Core. `hassfest` refuses it in a custom integration |

A test checks that each tested version is allowed by the manifest. Versions inside a
range but not in the table above are not tested. Installing the integration fetches
these packages from PyPI; this repository does not redistribute them. A release still
needs a review of licences and notices for exactly what it ships.

The hosted check runs [`hassfest`](https://github.com/home-assistant/core/tree/2026.12.2/script/hassfest)
(Apache-2.0) from Home Assistant's own image. It is a tool of that check only.

## Test profiles

The [stable Core 2026.12.2 profile](https://github.com/home-assistant/core/tree/2026.12.2)
and the [test plugin 0.13.375 profile](https://pypi.org/project/pytest-homeassistant-custom-component/0.13.375/)
are separate. The plugin pins Home Assistant Core 2026.10.4; it must not be added
to the 2026.12.2 environment or installed with its dependency checks disabled.
Each profile's exact Core selects its `cryptography` version within the declared
range. The shared list does not select wheels or cover transitive dependencies.

The backend's offline loopback evidence used hash-verified official PyPI wheels
for the five direct dependencies (using `cryptography` 50.0.2), plus
[`cffi` 2.0.0](https://pypi.org/project/cffi/2.0.0/) (MIT) and
[`pycparser` 3.12](https://pypi.org/project/pycparser/3.12/) (BSD-3-Clause), on
Linux AArch64 with CPython 3.13.5. That evidence applies to those synthetic
fixtures and artifacts only. It does not qualify Python 3.14, either Core
profile, a Marketplace package, or release redistribution. Any future shipped
integration needs its own exact artifact and notice review for its release
targets.
