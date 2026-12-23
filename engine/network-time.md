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
   limit for the difference of both clocks, and each question an upper limit. The result is the
   middle, and `error_ns` is half the distance.
4. Limits loosen with age. How fast both clocks drift apart is learned from limits that lie up
   to about half a minute apart. At first 0.1 % is assumed.

It is `Locked` while the error is at most `max_error_ns`, and twice that once it is locked.
There is no holding over: without a message for 5 s, or without an answer for 30 s, it is not
locked any more.

`Domain::time_base` is new with another grandmaster and after a jump of the time. Then work out
again everything that came from the old one. Another way to the same grandmaster is no change.

### Limits of the promise

- **`error_ns` trusts the master.** Everybody in the network can say that it is one. PTP
  version 2 has no protection that this follower could use.
- Clocks of this network that correct the time on the way (transparent clocks) are believed too.
- The difference in speed must be below 0.1 %. If it changes by more than 0.001 %
  within a short time, `error_ns` can be too small until the change is noticed.
- **A jump is believed from the second message that shows it.** Until then the old time stays,
  and it is wrong. For a jump forward that takes about two messages. For one backward it takes
  a question and an answer more, up to about two seconds. A jump smaller than the error at that
  time may not be noticed at all.
- A network that is always slower one way than the other makes an error that nobody can see.
  It is within `error_ns`, but it does not go away with time.
- Time stamps are made by software. How exact that is depends on the computer and its load.
  Hardware time stamps are not built.
- Not built: gPTP (802.1AS), peer delay, IPv6, being a master, and unicast.

`Clock::made_up` gives a clock for tests. `media` has the count of frames since 1970 and the RTP
timestamps. Use only these functions, so that nobody rounds in another way. `tai_now` always
gives a time of day and says whether it comes from the network. It is not for sound.

## Rate adaptation

`Adapter` takes frames from one clock and gives them out at the speed of another with the same
nominal rate. The caller says how late the output is, in frames. Half of an error is corrected in
about 1.4 s, and the lasting difference of the clocks is learned. The speed changes by at most
0.1 %. For more, use `skip`. It works with 32 samples around each place, so it needs up to
18 frames more than it uses. The same calculation was in the speaker program before.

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
on one computer, and runs only with `--include-ignored`. It shows that the messages travel and
that the error claimed there was true. It says nothing about a real network.
