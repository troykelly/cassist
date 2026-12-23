# Shared time for several speakers

First step towards the same music in sync on several speakers
([#17](https://github.com/troykelly/cassist/issues/17),
[#20](https://github.com/troykelly/cassist/issues/20)). `shared_time` lets a
speaker learn the sender's clock and the time at which each RTP sample is due.
The [local player](../docs/local-player.md#several-speakers) answers questions when
it sends to speakers, and the [speaker program](../docs/speaker.md) asks them. This
module plays nothing and measures no sound.

## How it works

1. The speaker sends a question by UDP and notes its own time.
2. The sender answers with the time it received the question, the time it
   answered, and one point of the stream: SSRC, RTP timestamp and due time.
3. The speaker notes when the answer arrived.

A question cannot arrive before it was sent, and neither can an answer. So each
exchange proves an upper and a lower limit for the difference of the two clocks.
It makes no guess about how the delay divides between both ways. `Offset` is the
middle of the tightest limits, and `error_ns` is half the distance between them.

Older limits stay in use but loosen by 0.5 ms for each second of age. That
assumes that the sender's clock runs at most 500 parts per million faster or slower
than the speaker's, measured by the speaker's. The
limits hold only while this is true. The error of `Due` also covers the time from
now until the sample is due, so ask again shortly before it.

If an exchange contradicts the limits, for example after one computer slept, or
if the sender started again, the old limits are dropped and `restarted` is true.
The user must then schedule everything again.

**Not every jump of a clock is noticed.** One that is smaller than the error at that
moment contradicts nothing, and the limits are then wrong by that much until better
exchanges replace them. An answer that already waited when this computer went to
sleep is wrong by the whole sleep, and shows no contradiction either. So use nothing
after a sleep until a question asked after it was answered.

## Message

Every message has 56 bytes, all numbers big-endian. Unused bytes are zero, and
any other message is dropped.

| Bytes | Question | Answer |
| --- | --- | --- |
| 0 to 3 | `CsTm` | the same |
| 4 | version, 1 | the same |
| 5 | 1 | 2 |
| 6 | 0 | 1 with a stream, otherwise 0 |
| 7 | 0 | 0 |
| 8 to 15 | random number | the same number |
| 16 to 23 | 0 | random number of this clock |
| 24 to 31 | 0 | time received, in ns |
| 32 to 39 | 0 | time answered, in ns |
| 40 to 43 | 0 | SSRC |
| 44 to 47 | 0 | RTP timestamp |
| 48 to 55 | 0 | time at which it is due, in ns |

## Decisions

- **Not PTP.** The [broadcast clock](broadcast-clock.md) needs network hardware
  with time stamps and a qualified time source. Ordinary computers have neither.
  This does not replace it, qualifies no profile and never feeds it.
- **Not NTP.** It depends on how each computer is set up, and it gives the time
  of day rather than the time of a sample.
- **Not RTCP sender reports alone.** They relate RTP timestamps to the sender's
  clock but do not tell how that differs from the receiver's. So receivers of
  other makers can play the RTP stream, but not in sync by this.
- **`CLOCK_MONOTONIC_RAW`.** Time services adjust the speed of the ordinary
  monotonic clock, which could break the 500 ppm limit. The raw clock exists only
  on Linux here. It stands still while the computer sleeps, which
  [later answers usually show](#how-it-works).

## Trust

For a trusted local network only. Messages are neither encrypted nor
authenticated. Both sides accept only a private, loopback or (IPv4) link-local
address, and the sender answers no other one. The speaker takes only the answer
to its latest question, from the exact address and port, with the random number
it sent. Someone who can read the network can still forge an answer. A flood of
questions costs the sender time, so whoever serves them must keep that away from
the thread that plays and limit how many it takes at once. The sender keeps
nothing about those who ask, and its answer is as long as the question, so
it cannot be used to amplify traffic.

## Cost and evidence

No thread, timer, queue or allocation. Each call handles at most one datagram and
never waits; the caller decides when to ask, and does so away from the renderer.
An exchange is two datagrams of 84 bytes with IPv4 and UDP headers. At four
exchanges a second, one speaker costs under 0.7 kB/s.

`cargo test --locked --offline --test shared_time` uses made-up clocks, whose true
difference is known: changing speed, unequal delays, loss, sleep, restarts,
damaged messages, and a stream of 30 days. Sockets are used on loopback only.

**Not shown by this:** accuracy on a real network, behaviour on Wi-Fi, real
clocks, a sound card, or that two speakers sound together.
