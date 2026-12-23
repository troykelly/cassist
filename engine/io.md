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
2. **One clock:** nanoseconds of `CLOCK_MONOTONIC`. Convert PTP, RTP and device times before you pass
   them on, with their possible error.
3. **An input says what it has,** with the time in its packets and the frames that it lost. It makes up no
   silence, and does not change the rate: the core does both.
4. **An output keeps the time.** Each block says when its first frame is to be heard. `lead_ns` says how
   early you need it.
5. **`listeners` is evidence.** An output can have many, each with what it heard and when. Without a
   measurement that is `None`, never a guess from the time of sending. Encode once for all of them.
6. **AES3 is never touched.** It goes only from an input to an output for AES3 with the same rate,
   channels and clock. The core refuses everything else, and never mixes it.
7. **An input waits for its sender.** If the sound stops, it is `Suspended` with a reason, the programme is
   silent, and the sound returns with the sender, once its clock is locked. That ends only when somebody
   stops the programme or plays something else. **An output does not come back:** if its device is lost or
   taken, it has `Ended`. After a restart of the engine nothing starts.
8. **One input, many programmes:** the core reads an input once and shares it. Do not open it twice.
9. **Settings are yours:** each kind brings its own, such as address, format and clock, as JSON. Refuse what
   is wrong at once, with a word.
10. Words for reasons and kinds are open: `[a-z][a-z0-9_]{0,63}`. No names, addresses or secrets in them.

## Not decided yet

Finding devices and streams, control by NMOS and OSC, video, and how the core adapts the rate of an
input with a clock of its own. Tell the owner of this file what you need, before you work around it.
