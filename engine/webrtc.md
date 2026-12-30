# WebRTC in and out

An input `webrtc` is a WHIP endpoint ([RFC 9725](https://www.rfc-editor.org/rfc/rfc9725)): one sender at a
time sends to the engine. An output `webrtc` is a WHEP endpoint
([draft](https://datatracker.ietf.org/doc/draft-ietf-wish-whep/)): any number of listeners hear it, and the sound
is encoded once for all of them. Opus, 48 kHz, stereo. The code is in
[`engine/src/io/kinds/webrtc`](src/io/kinds/webrtc.rs). Nothing in the engine opens one yet.

Each endpoint has one local address, one port for HTTP and for media, one token and one thread. There is no STUN,
TURN or relay. Packets and requests from outside the local network are dropped.

| Setting | Input | Output | Meaning |
| --- | --- | --- | --- |
| `listen` | yes | yes | A loopback address, see the limits |
| `port` | yes | yes | 1024 to 65535; without it, the system picks one |
| `token` | yes | yes | 16 to 256 characters; never shown again |
| `bitrate` | yes | yes | 64 to 510 kbit/s, 192 by default. An input asks its sender for it |
| `delay` | no effect | yes | 0 to 2000 ms, 200 by default: how long before its time a packet leaves |

## Tested

With [`tools/webrtc-lab`](../tools/webrtc-lab/run.py), on one computer, over the loopback, for 8 seconds with made up
tones. In each case the tones came out on the right channels and no frame was lost.

| Program | Sends to the engine | Listens to the engine |
| --- | --- | --- |
| Chromium 156 | yes | yes |
| GStreamer 1.26, with an ECDSA certificate given to it | yes | yes |
| GStreamer 1.26 as it comes | no, see the limits | no |
| MediaMTX 1.23, which passes the engine's own sound back to it | yes | yes |

## Cost

The thread of one WHEP endpoint in a release build, Linux arm64, 5 seconds each on a shared computer, so the times are
rough. "Before" looked for sound every 5 ms. The test `costs` measures this again.

| | Before: wake-ups, CPU per second | Now |
| --- | --- | --- |
| Nobody listens | 1.2, 0.12 ms | 0: only the few of its start |
| One listener, sound | 215, 18.4 ms | 66, 16.1 ms |
| Three listeners, sound | 215, 21.5 ms | 70, 18.5 ms |

- 50 of these wake-ups are the packets, one for each 20 ms. The others are mostly messages from the listeners.
- By the size of their parts, the queues hold about 125 KB for an output and 500 KB for an input. Before, it was about
  525 KB and 2 MB. Each listener has a DTLS buffer of 2 KB, and 64 KB until it is connected.
- **Not measured:** memory in use, a Raspberry Pi, bytes on the network, an input.
- **Not done yet:** two endpoints with the same sound encode it twice (`Line::bus` is not used), and each packet needs one
  system call for each listener.

## Lost packets

**To the engine:** `hears_all_that_was_not_lost` uses simulated time and tests random and burst loss.
It checks that all frames from delivered packets pass through in one epoch and that missing frames are reported as `Lost`.
It does not use sockets or measure wall-clock delay. `cargo test loss_table -- --ignored --nocapture` measures that delay
on loopback, for about 20 seconds per case, from the sender's write to the engine's read. Each run measures that host and
build, not a latency bound. In burst cases, another loss follows with a probability of 4/5.

**From the engine to Chromium:** `run.py chromium-loss` records browser receiver stats and aggregate relay packet counts.
The counts do not identify individual dropped packets. Browser concealment and jitter-buffer stats do not establish
when sound was heard or whether two browsers played in sync.

**Error correction inside Opus is off and not offered.** Measured with ropus: at 5 % loss the encoder does not use it. At
25 % it recovers speech (12 to 33 dB instead of about 0) but not music (no gain), and it forces music into a mode for speech.

## Limits

- **The other side needs an ECDSA certificate.** dimpl, the DTLS library, cannot check RSA. Browsers are expected to
  use ECDSA; Chromium does. **GStreamer's `webrtcbin` makes itself an RSA certificate and cannot connect as it
  comes.** The state then says `peer_certificate_not_ecdsa` for a minute. The lab gives GStreamer another certificate.
- **Nobody knows yet when a listener hears a sound.** The engine sends sender reports and paces packets by the time
  they are due, but Chromium did not accept the playout delay or the capture time for audio in its default offer. So
  each listener reports `heard: None`, and `delay` does not control what a browser buffers.
- **WebRTC is off for users until its security review has passed.** `listen` takes only a loopback address and says
  `tls_needed` for others, as the endpoints speak plain HTTP, and a token must not travel over that. The way out is to
  answer WHIP and WHEP on the TLS listener of the engine.
- **When an output is closed,** the engine discards its unsent audio. The sender schedules packets ahead of their due time
  by `delay` (200 ms by default, at most 2 s) plus encoder lookahead. This is sender timing only. How much audio, if any,
  a browser plays after closure is unverified.
- Keys are not wiped from memory after use.
- **Only sound:** the endpoint uses the audio section of an offer and refuses all others. It has no data channels.
- **It sends only to a peer that has shown where it is,** by a packet signed with its ICE password. Addresses that a peer
  only names are left out. One place sends, and it keeps loopback and network apart.
- **Bounds for each peer:** 32 addresses from which it can send, 100 waiting packets, and 8 KiB of the audio section, with
  at most 8 sections in the offer and 16 lines about senders. At most 64 peers wait for their connection. With the largest
  offers that are taken, these 64 kept 6.5 MiB in all, and one offer took at most 46 ms (debug build).
- No ICE restart: a sender or listener whose address changes connects again.
- Not tested: OBS, other browsers, a real network, loss on it, more than three listeners, long runs, macOS.
  Endpoints exist only on Linux so far.
