# Network time and rate adaptation

[`network_time`](src/network_time.rs) follows the clock of a professional audio network.
[`rate`](src/rate.rs) brings sound from one clock onto another. Both are for
[#74](https://github.com/troykelly/cassist/issues/74). Nothing in the engine uses them yet,
except that the [speaker program](../docs/speaker.md) shares the code of `rate`.

**No accuracy on a real network was measured.** Do not claim one.

## The follower

It follows a PTP version 2 clock (IEEE 1588-2008) over UDP and IPv4 multicast, with delay
request and response, as AES67, RAVENNA and SMPTE ST 2059-2 use it. It never sets a clock
and is never a master. It needs the right to use ports 319 and 320. The user gives the domain
and the address of the network interface.

1. It chooses the best master by its announcements, in the order of the standard. A new one
   counts from its second announcement. One is gone after three missing ones.
2. Each message is timed when the program reads it.
3. A message cannot arrive before it was sent. So each one from the master proves a lower
   limit for the difference of both clocks, and each question an upper limit. The time lies
   between them, and `error_ns` is the distance to the farther one.
4. Limits loosen with age. How fast both clocks drift apart is learned from limits that lie up
   to about half a minute apart. At first 0.1 % is assumed.

It is `Locked` while the error is at most `max_error_ns`, and twice that once it is locked.
Without announcements for three of their intervals, a message for 5 s, or an answer for 30 s (longer
if the master wants few questions), it is `Holding`: the time goes on at the last speed, and the error
grows by what is not known about that speed. This is no lock. It ends when the error is
five times `max_error_ns`, after 30 s at the latest, or 10 s after a message that contradicts it.
After a short lock the speed is less well known, so it ends sooner. **While holding, `error_ns` is an
expectation and no limit:** nobody can tell if a clock changes its speed then.

The time that is given is not simply the middle of both limits, because that moves with each
message. It follows the middle within some seconds, and always stays within the limits.
`Clock::read` and `Clock::find` give the state and the time together.

`Domain::time_base` is new with another grandmaster, after a jump of the time, and if the clock was
gone or not exact for so long that a jump could not be seen. Then work out
again everything that came from the old one. Another way to the same grandmaster is no change.

Reading the clock never waits and takes no lock.

### Limits of the promise

- **`error_ns` trusts the master.** Everybody in the network can say that it is one. PTP
  version 2 has no protection that this follower could use.
- Clocks of this network that correct the time on the way (transparent clocks) are believed too.
- The difference in speed must be below 0.1 %. Local time is
  `RawTime`, which no time service of this computer bends.
- **`error_ns` of a `Locked` clock is never too small as long as the time of the master does not
  jump. After a jump, it can be too small only until the first message that shows it.** Nobody can
  know of a jump before that. The speed of both clocks must be steady to 0.005 %, see the table.
- **A message that contradicts the time** ends the lock at once. The state is `Holding`: the time
  goes on, but it is no lock, and the master is asked at once. For people: "Network clock changed.
  Finding it again." The sound must not jump because of it.
- **A jump counts** only when at least three messages from both directions agree with each other
  and not with the old time. Then the time and `time_base` are new. If a change
  of speed could explain it too, two messages are enough. So a single message that is wrong by a small
  amount can lead to a new `time_base` without need. That does no harm: others only begin anew.
- **If this program stood still** for more than 20 ms, the error grows at once by 0.2 % of that
  time, and the master is asked. A reader does the same if the last state is over a second old.

This is from simulated runs with 8 messages and one question a second, 40 to 60 for each line,
with random delays up to 0.2 ms and no lost messages. A real network can be worse:

| Change | `Locked` with a wrong error for at most | New `time_base` |
| --- | --- | --- |
| Jump forward by 1.5 ms or more | 0.12 s, until the next message | always |
| Jump back by 1.5 ms or more | 0.5 s, until messages came late for 0.3 s | always |
| Jump back by 1 ms | until the next question that is answered. With one in 4 s and 5 % of messages lost, a reviewer saw 11 s | nearly always |
| Jump by 0.3 ms | 5 s, by up to 0.3 ms | not measured again |
| Speed of either clock changes by 0.04 to 0.05 % | 1 s, by up to 0.4 ms; with delays up to 1 ms, 4.5 s and 1.3 ms | often: it looks like a jump |
| Speed changes by 0.01 % | 8 s, by up to 0.3 ms; with delays up to 1 ms, 10 s or more | sometimes |
| One wrong message | normally not. One that fits what is known cannot be noticed: see below | no |

**The master must send the right time.** A single wrong message that lies within the present error
fits, and nobody can notice it. If the master allows few questions, the error is large in between,
and then even one that is wrong by some milliseconds can fit. With one question in 64 s, the clock
was `Locked` only about half of the time at a limit of 2 ms.

What delay is usual in the network is learned over about ten seconds, and messages count as late only
beyond twice that. So a busy network costs few locks, but a small jump back is noticed later there. If
messages suddenly come much later than usual for 0.3 s, that looks like a jump back: the lock is lost
for a moment and the master is asked. In simulated runs of 200 s with one question a second allowed:

| Network | `Locked` | Lock lost |
| --- | --- | --- |
| Delays up to 2 ms, 8 or 128 messages a second | over 99 % | never |
| Three of four messages 3.4 ms late | 98 % | 8 times and never |

In a jammed network, a jump back that is not clearly larger than the jam stays hidden longer. A
reviewer found, before any message showed it: with three of four messages 3.4 ms late, 15 s for 3 ms, 1.3 s for
5 ms and 0.3 s for 10 ms. **The master should allow at least one question in 4 s.** With one in 16 s and
a jump every 30 s, it was wrong for up to 38 s without a message that showed it.

The speed counts as steady if it changes by at most 0.005 % in all. **The time of day of a computer is
a bad master:** if a time service sets it, that is a jump, and if it bends it, the speed changes by far
more than this.

A second simulation lets the program, the master, each message and the reader stand still at any step,
for up to 300 ms. Its judge knows only the claims, the messages and the true time. In 400 runs of 80 s
without a jump there was no wrong claim and no jump was found. In 600 runs for each of 18 jumps from
0.5 ms to 1 s, no wrong claim came after a message that contradicted the last one. With such stalls,
small jumps are often taken for messages that were long on their way. Then the time is found again, but
`time_base` stays the same. A new one came for 45 % of the jumps of 0.5 ms, 84 % of 1 ms, 94 % of 1.5 ms, and
for all of 3 ms and more. A reviewer's own simulation of an earlier version, with 480,000 jumps, and of the version
before this one with 230,400, other stalls and lost messages, found no wrong claim either.

- A network that is always slower one way than the other makes an error that nobody can see.
  It is within `error_ns`, but it does not go away with time.
- Time stamps are made by software. How exact that is depends on the computer and its load.
  Hardware time stamps are not built.
- If the network interface is removed and comes back, it joins the group again. That worked with
  a virtual interface, both when it was gone for 12 s and when it was replaced at once.
- With another grandmaster, the old time ends at once, and there is none until the new one is
  known. It is not held.
- Not built: IPv6, being a master, and unicast. gPTP is [apart from it](#gptp-for-avb-and-milan).

`Clock::made_up` gives a clock for tests. `media` has the count of frames since 1970 and the RTP
timestamps. Use only these functions, so that nobody rounds in another way. `tai_now` always
gives a time of day and says whether it comes from the network. It is not for sound.

### What it costs

Counted in the code, with 8 messages with the time, one announcement, one question and one answer
in a second. Time and memory of the processor were not measured.

| | |
| --- | --- |
| Wake-ups without a clock | one each 10 s |
| Wake-ups with a clock | one for each message and one for each question, about 11 a second. The kernel drops the questions and answers of all other devices before that |
| Calls to the kernel for each message | 2: wait and read |
| Memory that is taken while it runs | none, except at most 16 entries to learn the speed |
| Reading the clock | copies 72 bytes, without a call to the kernel or a lock |

## gPTP, for AVB and Milan

`Clock::follow_gptp` follows a clock of IEEE 802.1AS over plain Ethernet. It gives the same `Clock` as
above. **It was never tried with a real switch, a real device or another program,** only with a made-up
neighbour over virtual network cards.

- **It follows only the device at the other end of the cable.** It asks once a second how far that
  one is. Only a neighbour that is near enough takes part, and only its time
  counts. `GptpStatus::link` says `Capable`, or why not: `NoAnswer`, `Proving`, `TooFar`, `Several` or `NoCard`.
  It can be `Capable` without a grandmaster. **Without it, nothing may be reserved.** One impossible time
  stamp does not end it. A distance that comes near the limit may go beyond it by an eighth.
- **If the network card is removed,** the follower needs a new socket, also if another card gets the same name.
  If only the cable was out, it goes on by itself.
- **A real AVB switch is not possible yet.** It normally takes a neighbour only up to 800 ns away. That needs
  time stamps made by the network card, and nothing switches those on yet. With the time stamps of the
  kernel used here, this computer seems to be several microseconds away. That follows from the way it is
  measured; no switch was at hand to try it.
- **The grandmaster** is the one that the neighbour names. This is never a grandmaster itself. So with
  two computers with Cassist on one cable and nothing else, there is no time, and so no sound over AVB.
  `GptpStatus` has the identity and the way to it also before the lock, and counts locks and their ends.
- **The time** is a straight line through the last four seconds of measurements. Three in a row that agree
  with each other and not with the line are a jump, and so is a new count of jumps from the grandmaster.
  Then `time_base` is new. Without accepted Sync samples or Announce messages for three of their
  respective intervals it leaves `Locked`. A socket error immediately removes link qualification;
  the previous time can still be `Holding`, for 30 s at most. If the follower thread ends,
  the time is `Lost` and its published link is no longer `Capable`.
  If the same grandmaster comes back in that time, all goes on as before.
- **Transmit timestamps** are matched by payload on a fresh, dedicated socket configured for one
  software transmit timestamp per send. The 64-entry list prevents reuse of recent unresolved
  payloads even after a link error. The next question skips any retired sequence numbers without
  delaying the exchange. A late completion within the timestamp age limit removes its
  entry without updating the clock. Overflow discards the oldest entry without stopping sends.
  Request payloads repeat after about 18 hours in normal operation. The one-second software timestamp
  age limit rejects completions from a previous wrap unless the wall clock changed enough to make
  the old timestamp appear recent. Response payloads also contain the request's receive time.
  Each drain reads at most eight records, including records without timestamps.
- **The error** is made of the way to the neighbour, of what a time stamp can be off, and of the
  measurements that lie furthest from the line. How far the kernel's time stamps are off is set to 5 us.
  **That is a guess.** So `error_ns` is no proved limit here, unlike above. In a reviewer's simulation it was
  never wrong with time stamps that were 1 us off. If one in four came 80 us late, 1 of 700 looks was wrong,
  by up to 76 us.
- **Anybody on the cable can send wrong messages,** and nothing in this protocol protects from that.
  Questions from strangers share the same answer allowance as those from the neighbour (a burst
  of eight, replenished at ten per second).
  If more than one responder answers each of three consecutive questions, the follower marks the link
  `Several` and stops asking for five minutes, as the standard requires.

| At most off, with a made-up neighbour | |
| --- | --- |
| Simulated, time stamps up to 40 ns off, 2 minutes | 33 ns |
| Over virtual network cards with the kernel's time stamps, busy ARM64 machine, 11 runs of 15 s | 1.0 to 2.1 us in ten, 84 us in one |

It needs a raw Ethernet socket. Whoever opens that needs a right, and the follower does not. A reviewer
counted 10 wake-ups a second while it follows. With no transmit completion, polling can wake the
thread about 50 times for each unanswered timestamp request, in addition to its normal wake-ups.

## Rate adaptation

`Adapter` takes frames from one clock and gives them out at the speed of another with the same
nominal rate. The caller says how late the output is, in frames. Half of an error is corrected in
about 1.4 s, and the lasting difference of the clocks is learned. The speed changes by at most
0.1 %. For more, use `skip`, which is a hard cut and can click. It works with 32 samples around
each place, so it needs 18 frames more than it uses. The table for this has 16 KB and exists once
in a program. The same calculation was in the speaker
program before.

- It is not for other rates, such as 44.1 to 48 kHz.
- Sound above 20 kHz (at 48 kHz) is made quieter.
- If the caller only knows how full its buffer is, it must smooth that value first.

`Readings` puts a straight line through the last readings of a device that says which frame it
plays and when. Work out from it when the *next* frame that is written will be heard, and give
`behind` for that moment. A comparison with what is heard now would correct too late and swing.

`Delay` gives a live input more delay while it plays. In a pause, it puts in the whole missing
time as silence. A pause is real if every channel stays at or below -70 dB of full scale for 500 ms.
Until then the sound runs at most 0.09 % slower, so one second needs about 19 minutes. These
limits are chosen, not tested by ear. Noise of the input below -70 dB stops during the added
silence. Never use it for AES3.

## Tests

`cargo test --locked --offline --lib network_time` and `rate` use made-up clocks and networks: other
speeds, random delays, jumps, damaged messages, other domains. One more test uses real sockets
on one computer. It is ignored in `cargo test`, and `bin/check-multicast` runs it. It shows that the messages travel and
that the error claimed there was true. It says nothing about a real network.
