# Inputs and outputs

[`engine/src/io.rs`](src/io.rs) is what every live input and every output has in common. A live
input feeds a programme just as a file does, and any output can play it. First version: traits, types
and registration. **Nothing in the engine uses it yet**, and no kind exists.

## Adding a kind

Change only your own file in [`engine/src/io/kinds`](src/io/kinds), and add more below a folder of the
same name. There is no list to edit. Until your `register` adds something, the kind does not exist.

```rust
pub(super) fn register(registry: &mut Registry) {
    registry.add_input(Reason::new("vban"), Vban);
}
```

## Rules

1. **Nothing waits.** `read` and `write` are called by the renderer. Sockets, handshakes and buffers are
   on a thread or task of yours, behind a bounded queue. What is not there is `Empty`; what has no room
   is lost for you alone.
2. **One local time:** nanoseconds of `CLOCK_MONOTONIC`, not of the raw one. Convert PTP, RTP and device
   times before you pass them on, with their possible error.
3. **An input says what it has,** with the time in its packets and the frames that it lost. It makes up no
   silence, and does not change the rate: the core does both. If the format is not known at first, or
   changes, say `NewFormat`.
4. **An output keeps the time.** `begin` gives a line: this frame at this time, and from there on evenly.
   Whoever puts a sample count into packets counts from `reference_ns`, never from `due_ns`. A new line
   means: drop what it replaces, and start again. `lead_ns` says how early you need the frames; if nobody
   answers you, make it a setting and send that much earlier.
5. **`listeners` is evidence.** An output can have many, each with what it heard and when. Without a
   measurement that is `None`, never a guess from the time of sending. Encode once for all of them. If you
   cannot know whether anybody listens, return `false`: clients then say "sending", not "connected".
6. **AES3 is never touched.** It goes only from an input to an output for AES3 with the same rate,
   channels and clock. The core refuses everything else, and never mixes it.
7. **An input waits for its sender.** If the sound stops, it is `Suspended` with a reason, the programme is
   silent, and the sound returns with the sender, once its clock is locked. That ends only when somebody
   stops the programme or plays something else. **An output that took a device does not come back:** if that
   is lost or taken, it has `Ended`. One that only offers a stream is `Suspended` while it has no listener
   or no reservation. After a restart of the engine nothing starts.
8. **One input, many programmes:** the core reads an input once and shares it. Do not open it twice.
9. **Settings are yours:** each kind brings its own, such as address, format and clock, as JSON. Refuse what
   is wrong at once, with a word.
10. Words for reasons and kinds are open: `[a-z][a-z0-9_]{0,63}`. No names, addresses or secrets in them.

## What the core will do

- **It holds the delay** that evens out late packets. An input passes frames on as soon as they are in order,
  and calls a hole `Lost` after a short wait of its own.
- **An output with a shared clock gets its frames without a hole,** already at the speed of that clock.
- **One speed for each programme:** that of PTP or gPTP if one of its inputs or outputs uses it, or else of
  this computer. `due_ns` follows it. For every other clock, the core adapts the rate, by the
  `Adapter` of speaker-sync. That also goes for a second domain in one programme.
- **A longer lead** counts from the next line, so that all outputs get a short gap together.
- **The owner's correction** for one output glides by at most 1 ms a second within `due_ns`. For more, or with
  `reference_ns`, that output alone gets a new line.
- **Commands** from devices, OSC and NMOS go through one place in the engine, so that rights and rules are
  the same for all.

## Not decided yet

Finding devices and streams, how settings are changed and read back (NMOS needs one step that works or changes nothing), and video. Tell the owner of this file what you need, before you work around it.
