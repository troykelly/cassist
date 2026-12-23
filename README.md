# cassist · Cast Assist

A local-first broadcast engine for synchronised speakers. Change the mix, not
the receiver's stream. This repository is a **scaffold**, not a working player.

| Area | Responsibility |
| --- | --- |
| [Engine](engine/) | Standalone 64-bit Rust service, media graph, clock and transports |
| [API](api/) | Public contracts, client libraries and local interactive playground |
| [Android](android/) | Free LAN control and optional remote control |
| [Cast receiver](receiver/) | Custom Web Receiver for speakers and displays |
| [Marketplace integration](custom_components/cassist/) | Home Assistant devices and actions |
| [Supervisor app](home-assistant/apps/) | Optional managed engine host |
| [Cloud](cloud/) | cassist.app, portals, backend and email; **never** a media path |
| [Documentation](docs/) | Requirements, architecture and development guides |

Start with the [development guide](docs/development.md) and run `bin/check`.
To play music on a Debian computer, [install a release](docs/private-install.md#from-a-release), or build the
newest state yourself with [first install](docs/first-install.md). To control it from Home Assistant, see
[its guide](docs/home-assistant.md).
Read the [licence map](LICENSE) before reuse. This is a mixed-licence repository.

This is a work in progress - check back soon.
