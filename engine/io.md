# Inputs and outputs

The engine is a router. **Inputs** and **outputs** exist on their own, and **routes** lead from any
input to any outputs, or nowhere. [`engine/src/io.rs`](src/io.rs) is what every kind of them has in
common: traits, types and registration. The public registry can open kinds, but the daemon does
not yet open them for playback.

Each has two sides. `Input` or `Output` is for the renderer alone, and never waits. `Control` is for the
API: the state, the settings in force, changes, listeners, volume and what goes wrong.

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
2. **One local time:** `RawTime`, which is `CLOCK_MONOTONIC_RAW`. Time services bend `CLOCK_MONOTONIC`, and so
   `Instant`, by up to 10 % while they correct the time of day. Never use those where the sound is; a test
   looks for them.
   - **Waiting:** Linux cannot sleep on this clock. `RawTime::wait` sleeps for most of the time that is left,
     and looks again. A `poll` or a timer gets a relative time too, and no more than 8/9 of it at once.
   - **Other clocks:** convert PTP, RTP and device times before you pass them on, with their possible
     error. ALSA can give the raw clock itself: ask for it (`SNDRV_PCM_TSTAMP_TYPE_MONOTONIC_RAW`).
   - **JACK:** convert none of its times, since they come from different clocks in different servers. Count
     the frames since the beginning of its cycle (`jack_frames_since_cycle_start`), and read `RawTime` beside it.
   - **A time of `CLOCK_MONOTONIC`** becomes a raw one with `RawTime::of_monotonic`, once, right after reading.
     Never one that lies far away: a second can become a tenth of a second wrong.
   - **`broadcast_clock` still counts in `CLOCK_MONOTONIC`:** its numbers are no `RawTime`.
   - **Outside of Linux** nobody can read this clock yet, so `RawTime::now` does not exist there. A kind that
     needs it is built for Linux only: `#[cfg(target_os = "linux")]` for its module and its `register`.
3. **An input runs whether or not it is routed.** It says what it has, with the time in its packets and
   the frames that it lost. It makes up no silence, and does not change the rate: the core does both. If
   the format is not known at first, or changes, say `NewFormat`.
4. **An output keeps the time.** `begin` gives a line: this frame at this time, and from there on
   evenly. Whoever puts a sample count into packets counts from `reference_ns`, never from `due`. A
   new line means: drop what it replaces, and start again. `lead_ns` says how early you need the frames;
   if nobody answers you, make it a setting and send that much earlier.
5. **`listeners` is evidence.** An output can have many, each with what it heard and when. Without a
   measurement that is `None`, never a guess from the time of sending. Encode once for all of them. If
   you cannot know whether anybody listens, return `false`: clients then say "sending", not "connected".
6. **AES3 is never touched.** It goes only from an input to an output for AES3 with the same rate,
   channels and clock. The core refuses everything else, and never mixes it.
7. **An input waits for its sender.** If the sound stops, it is `Suspended` with a reason, its routes
   are silent, and the sound returns with the sender, once its clock is locked. That ends only when
   somebody removes the input or the route. **An output that took a device does not come back:** if that
   is lost or taken, it has `Ended`. A stream that requires and can detect a listener or reservation
   is `Suspended` when that prerequisite is absent. A multicast output that cannot detect listeners
   reports local readiness only. **Say `takes_a_device`** if others could use the device, such as a
   speaker: the core then opens it only when an input that plays is routed to it, and drops it after
   that. After a restart of the engine, no player starts and no device is taken.
8. **One input, many routes:** the core reads an input once and shares it. Do not open it twice.
9. **Settings are yours:** each kind brings its own, such as address, format and clock, as JSON. Refuse what
   is wrong at once, with a word, and take in `open` what exists once, such as a port. `Control::settings`
   gives what is in force, with nothing left open and `SECRET` for each secret. `Control::apply` changes
   everything or nothing. If you leave it out, the core ends yours first and then opens another one, with a gap.
10. **Say what goes wrong.** `Control::report` gives sums, such as frames lost, and events, such as a lost
    connection with its reason, so that clients can tell the user. Keep at most `MAX_EVENTS`, and count what
    you drop. Keeping them must not hold up the renderer. If you notice nothing, return `false`: that is
    "unknown", not "well".
11. **Who sends to an input** is told by `Control::senders`, for clients with the right to change the setup. Their
    addresses appear nowhere else.
12. Words for reasons and kinds are open: `[a-z][a-z0-9_]{0,63}`. No names, addresses or secrets in
    them.

## What the core will do

- **It holds the delay** that evens out late packets. An input passes frames on as soon as they are in
  order, and calls a hole `Lost` after a short wait of its own.
- **An output with a shared clock gets its frames without a hole,** already at the speed of that clock.
- **Routes and mixing:** by the graph in [graph.md](graph.md). Each route has a gain. Several inputs to
  one output are mixed. Changes to several routes are one step. AES3 has direct routes only: one input,
  no gain, no mixing.
- **Players** are inputs that the engine makes: files, a queue, play, pause, seek. So are announcements,
  and later a mix. Only a player has a transport.
- **One speed for all that are joined by routes:** that of PTP or gPTP if one of them uses it, or else
  of this computer. `due` follows it. For every other clock, a second domain too, the core adapts the
  rate, by the `Adapter` of speaker-sync.
- **An output with a clock of its own** is steered ahead, not by its last error, because its buffer lies
  between: frame `n`, written now, will be heard at `at.ns + (n - frame) / rate`, with the measured speed
  of the device. The input frame due then, minus the position of the `Adapter`, is what it corrects.
  `error_ns` serves only to ignore bad readings and to show the state. More than a few milliseconds need a new line.
- **Health:** the core gathers the facts of `report` for each input and output, adds what it sees itself, and
  gives clients a plain word and the details. They stay on this computer. Telemetry is a separate choice of the
  owner, off by default.
- **Joining:** an output that starts holds up nobody. It joins with the first frame that is due
  after its own `lead_ns`. With a live input that has less lead than that, it is late at first.
  Nothing waits for the slowest output, unless a client asks for a common start of several.
- **A longer lead** of one output gives the others no gap. Files are read ahead for it; with a live input, the
  common delay glides slowly.
- **Encoding once:** `Line::bus` names the sound. Outputs of one kind with the same `id` and format get the
  same frames, bit for bit, and `first` says which belong together. They can share one encoded stream.
- **What somebody does at a device or a sender** is told by `Control::command`, and decided in one place. At an
  output, pause and stop act on its route. At a sender, they act on that input.
- **The owner's correction** for one output glides by at most 0.9 ms a second within `due`. For more,
  or with `reference_ns`, that output alone gets a new line.
- **One API** for the app, Home Assistant, OSC, NMOS and agents, with lasting ids. Enabling, disabling,
  and staged changes are its matter, not that of a kind.

## Not decided yet

Finding devices and streams, and video. Tell the owner of this file what you need, before you work
around it.
