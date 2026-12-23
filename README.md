# cassist · Cast Assist

Cassist plays the music files of a Linux computer through its sound card. You control it on
that computer or from Home Assistant. It needs no account and no cloud.

![The player in Home Assistant: title, position, previous, pause, next, stop and Browse media](docs/images/home-assistant-player.png)

| State | What |
| --- | --- |
| **Works, as a preview** | The player on Debian 12 and 13, its installer, and control from Home Assistant |
| **Experimental** | Books and podcasts from an Audiobookshelf server, several speakers together, and an Android app that you build yourself |
| **Does not work yet** | Google Cast, control from outside your home, and apps from an app store |

Nobody has tried it with a real sound card, on a Raspberry Pi, or with real speakers in several
rooms yet. Your help is welcome: the [listening test](docs/listening-test.md) takes 15 minutes.

- **Install the player:** [from a release](docs/private-install.md#from-a-release), or [build the newest
  state yourself](docs/first-install.md).
- **Control it from Home Assistant:** see [its guide](docs/home-assistant.md).
- **All commands of the player:** see the [player's guide](docs/local-player.md), also for
  [Audiobookshelf](docs/local-player.md#audiobookshelf). For several speakers, see
  [the speaker program](docs/speaker.md).

The goal is a local broadcast engine for synchronised speakers: change the mix, not the
receiver's stream. The [requirements](docs/README.md) describe it. The parts of this repository:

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

To develop, start with the [development guide](docs/development.md) and run `bin/check`.
Read the [licence map](LICENSE) before reuse. This is a mixed-licence repository.
