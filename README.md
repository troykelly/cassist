# Cassist

Cassist is an audio router for your own network. Its purpose is to play audio in perfect
sync across devices that have nothing in common: Google Cast speakers, multicast receivers
and professional audio equipment.

The plan: there are inputs, for example a book, a radio stream or a microphone in the network,
and there are outputs. Routes connect them: one input to many outputs, or to none. Home
Assistant, the Android app, AI agents and a web page that is easy to use all manage the same
things.

**It is under development. No protocol works end to end yet, and there is no release.**

## What it is for, and where it stands

Each protocol is planned in both directions, in and out. "Parts" means code with tests of our
own, never tried against a program or device of others.

| Protocol | Today |
| --- | --- |
| **Now (MVP)** | |
| Web interface, API and MCP server | API: parts, for one player and for sessions of an earlier design. A mixing graph exists in the engine, but not yet as inputs, outputs and routes that one can manage. Web interface and MCP server: not started |
| Discovery: the app, Home Assistant and VLC find Cassist by themselves | Not started |
| Google Cast, in and out | Parts: code that can keep a list of discovered devices, a decoder used only in tests, and a receiver's screens as a web page, not yet a Cast app. Nothing is found in a network, and nothing is cast |
| RTP / RTSP | Parts: sending and receiving RTP by multicast between our own programs. No RTSP |
| AES67 | Parts: packets, session descriptions and clock calculation |
| RAVENNA, SMPTE ST 2110-30 and ST 2110-31, AVB / TSN, Milan | Not started, but for names of their clocks |
| AMWA NMOS, JACK / NetJACK2, WebRTC, VBAN, Open Sound Control | Not started |
| Sendspin, in and out | Not started |
| **Next version** | |
| NDI, Snapcast, SlimProto, UPnP / DLNA, Icecast, Shoutcast, AirPlay 1 and 2 | Not started |

Cassist is not certified by Google or by any other owner of these protocols. The [binding
scope](docs/README.md#binding-scope) has the exact list, and the [acceptance
gates](docs/broadcast-mvp.md) say when an item counts as done.

Control from [Home Assistant](docs/home-assistant.md) and from Android is part of Cassist. Both
can control only the local player so far.

**For developers only:** that [local player](docs/local-player.md) plays files through the sound
card of a Linux computer. It helps to test the engine and the controls. It is not what Cassist
is for.

## The parts of this repository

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
