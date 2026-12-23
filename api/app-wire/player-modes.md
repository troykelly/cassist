# Repeat and shuffle · v1 binding

An addition to the [local player extension](local-player.md). A paired client sees whether the player
repeats and shuffles, and can set both. Without this addition, everything stays as the local player
extension says.

## Negotiation

The client offers exactly one `Cassist-Player-Modes: 1` header beside `Cassist-Local-Player: 1`. An
engine that supports it, and echoes the other header, echoes exactly one. The rules for a missing,
duplicate or malformed offer or echo are [the same](local-player.md#negotiation). It is independent of
other additions. Only on a connection with both echoes does what follows apply.

## Snapshots

Every snapshot, in a watch result and in an event, has one more field, `modes`, also while nothing plays.
It is an object with [exactly these fields](player-modes.schema.json):

| Field | Meaning |
| --- | --- |
| `repeat` | `off`; `all` for the whole folder; or `one` for the track that plays. A single file repeats with both |
| `shuffle` | Whether the files of a folder play in any order, each once |
| `applies` | `false` only while a whole book or episode from a music server is the current one: neither has an effect on it |

All three are always there. `applies` is `false` only while a whole book or episode is the current one,
playing, paused or failed. It is `true` in every other case, also for a single file, for one file of a
book, and after a `stop`. It changes in the same snapshot as the track. While it is `false`, both commands
are still `accepted`, and count for what plays next. A client can hide its buttons then. A client that may
only read sees all three.

## Commands

`localplayer.command` also takes `{kind: "repeat", mode}`, with `off`, `all` or `one`, and
`{kind: "shuffle", on}`, with `true` or `false`. Both need the right to control: with only the right to read,
they get `forbidden`. They are accepted also while nothing plays. Without this addition, and with any
other value, they are an `invalid_request`.

- What plays goes on, and `trackInstance` stays the same when either is set. It is no jump.
- Every new round of a track is a new playback, with a higher `trackInstance`, also with `one`. So a `seek`
  that was meant for the round before gets `stale_track`.
- With `one`, a track repeats only when it ends by itself. `next` and `previous` change the track as always.
- A change causes one event, with `modes` and the new `queue.position` together. Setting the value that it
  already has is `accepted` and causes none. Several changes within a second can come as one event.
- `queue.position` counts in the order of playing, so with `shuffle` too. When `shuffle` is turned on, what
  plays becomes the first, and all others follow it. When it is turned off, the folder goes on from the
  present file in its own order.
- `next` on the last file goes to the first if the folder repeats, also with `one`. On a single file it
  always stops, also if the file repeats. `previous` on the first file plays that one again from its
  beginning, whatever is set. It never goes to the last one.
- With `all` and `shuffle`, every round has the same order.
- If no file in the folder can be played, the state becomes `failed`, whatever is set.
- Both belong to the player, not to a controller. They stay through `stop` and through a `play` of anything
  else. After a restart of the player, they are `off` and `false`, and the first snapshot says so.

Both count under the normal [limits](local-player.md#limits), like all other commands: one without a reply
per controller, and never sent again after an [unknown outcome](local-player.md#unknown-outcomes).
