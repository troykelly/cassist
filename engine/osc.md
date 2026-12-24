# Open Sound Control

Controllers and programs that speak Open Sound Control (OSC), such as TouchOSC, QLab or a mixing desk, can
control Cassist and show its state. **Nothing in the engine starts this yet:** the parts are in
[`src/osc.rs`](src/osc.rs), and the engine's router comes later.

It is written from the public [OpenSoundControl Specification 1.0](https://opensoundcontrol.stanford.edu/spec-1_0.html),
over UDP and TCP. Over TCP, both ways to separate packets work: the size before each packet (version 1.0), and
SLIP (version 1.1). Cassist answers in the way that the other side uses.

> **Anybody in the same network can listen or pretend to be an allowed sender. Use it only in a network you trust.**

Over UDP, a device in your network can pretend to be your controller: it can then see what Cassist tells and, if that
controller has `control`, change the volume, the music and the routes. Over TCP it cannot pretend that.

## Setting it up

It is off until you add a program that may send. For each one you enter:

| Field | Meaning | If you change nothing |
| --- | --- | --- |
| Address | The IP address of the controller | - |
| Access | `view`: only sees the state. `control`: can also change things | `view` |
| Feedback port | Where the controller listens for UDP. Over TCP, everything goes back on the same connection | 9000 |
| Titles | Whether it gets the titles of what plays | no |

In the controller, enter the address of this computer and port 8000, for UDP or TCP. TCP is the better choice if
the controller has it: a message over UDP can get lost, or arrive twice.

## What it can do

`ID` is the lasting id of an input, output or group, for example `k7Qm_2`. **Send `/cassist/state` to see all ids with their names.**
Cassist tells each value at the same address at which you set it, so a fader or a lamp follows by itself.

| Address | Values | Set | Told |
| --- | --- | --- | --- |
| `/cassist/subscribe` | none, or 1 | Tells everything now, and then each change | |
| `/cassist/unsubscribe` | none, or 1 | Ends that | |
| `/cassist/state` | none, or 1 | Tells everything once | |
| `/cassist/output/ID/volume`, `/cassist/group/ID/volume` | 0.0 to 1.0 | yes | yes |
| `/cassist/output/ID/source`, `/cassist/group/ID/source` | Ids of inputs, or one empty text for silence | Exactly these play there | Only for outputs |
| `/cassist/output/ID/available` | 0 or 1 | | yes |
| Only for a player: `/cassist/input/ID/play`, `pause`, `stop`, `next`, `previous` | none, or 1; 0 does nothing | yes | |
| Only for a player: `/cassist/input/ID/seek` | Seconds from the beginning | yes | |
| `/cassist/input/ID/state` | `playing`, `paused`, `stopped`, `waiting`, `failed`, or `removed` | | yes |
| `/cassist/input/ID/playing` | 0 or 1, for a lamp | | yes |
| `/cassist/input/ID/title` | Text | | If you allowed titles |
| `/cassist/input/ID/name`, `/cassist/output/ID/name`, `/cassist/group/ID/name` | Text | | yes |
| `/cassist/route/INPUT/OUTPUT/on` | 0 or 1. If something else plays there, 1 is refused | yes | yes |
| `/cassist/route/INPUT/OUTPUT/gain` | Decibels, -90 to 12 | yes | yes |
| `/cassist/route/INPUT/OUTPUT/mute` | 0 or 1 | yes | yes |
| `/cassist/route/INPUT/OUTPUT/fade` | Decibels, and seconds up to 600 | yes | |
| `/cassist/error` | The address, and a word | | When something was refused |

- Numbers can be `int32`, `float32`, `int64`, `double`, or true and false.
- **A value outside its range is refused, not cut:** a volume of 40 is a mistake and not the loudest one.
- Address patterns work: `/cassist/output/*/volume` sets the volume of all outputs. More than 64 matches are
  refused. Only `subscribe`, `unsubscribe` and `state` must be written out.
- A bundle with a time up to 60 seconds ahead waits for it. A bundle can have up to 128 messages, and is answered
  with the whole state at most once and with one `/cassist/error`, the first. What waits can take 64 KiB in all.
- After a restart of Cassist or of the controller, subscribe again. That may be repeated at any time.
- Changes are told at most 20 times a second.
- Over UDP, the whole state is told at most once in 5 seconds; who asks again meanwhile gets the changes at once and
  the whole state after that time. Cassist sends at most about 64 KiB a second to each controller, and only to the
  address and feedback port that you entered.
- Words after `/cassist/error`: `address_unknown`, `value_invalid`, `not_allowed`, `too_many`, `too_far_ahead`,
  `packet_invalid`, and those of the engine, such as `output_busy`.

It never reaches pairing, setup, secrets or network addresses.
