# Items that are copied before they play · v1 binding

An addition to the [local player extension](local-player.md). An item of a music server, such as an
Audiobookshelf book, must be copied before the player can play it, which can take minutes. With this
addition the player accepts such a `play` at once, says how far the copy is, and starts it by itself.
Without it, everything stays as the local player extension says: such a `play` is rejected with
`library_busy`, and nothing starts by itself later.

## Negotiation

The client offers exactly one `Cassist-Player-Preparing: 1` header beside `Cassist-Local-Player: 1`.
An engine that supports it, and echoes the other header, echoes exactly one. The rules for a missing,
duplicate or malformed offer or echo are [the same](local-player.md#negotiation). Only on a connection
with both echoes does what follows apply.

## Snapshots

Every snapshot, in a watch result and in an event, has one more field, `preparing`. It is null, or an
object with [exactly these fields](player-preparing.schema.json):

| Field | Meaning |
| --- | --- |
| `id` | An identifier of the chosen item for this controller. It can be used for a `play` |
| `title` | The title of the item, under the rules for [every title](local-player.md#browse) |
| `state` | See below |
| `percent` | 0 to 100 while it is copied. Null if that is not known, and in `ready` and `failed` |
| `error` | Why it failed. Null in every other state |

| `state` | Meaning |
| --- | --- |
| `copying` | It is copied, and starts by itself when it is complete |
| `held` | It is copied, but will not start by itself |
| `ready` | The copy is complete, and was not started |
| `failed` | There is no copy |

The errors are `source_unavailable` (the server cannot be reached, or does not send the item),
`source_no_space`, `not_found`, `unsupported_type`, `nothing_playable` and `library_io`.

A change of `preparing` is an event. A change of `percent` alone comes at most every 5 seconds. All
controllers with this addition see the same item, and see it again after they reconnect. The player
forgets it when it is restarted.

## Rules

- A `play` of an item that is not copied yet is `accepted`, and `preparing` becomes `copying`. What
  plays now goes on. `accepted` means only that the player has taken the wish.
- What is known at once is still a rejection: `library_io` if the server cannot be reached,
  `nothing_playable`, `unsupported_type` or `not_found`. `preparing` then does not change.
- When the copy is complete, it starts, with a new `trackInstance`, and `preparing` becomes null in the
  same snapshot. Until then `preparing` stays as it was, and so it does after any other `play` that was
  accepted. If other music plays and moves on to its next track in that moment, `preparing` can be null
  a little earlier. So between the waiting and the music no snapshot looks as if nothing were going on. A
  `cancelPreparing` in that moment is rejected with `not_active`, because the music is already starting. A
  book or an episode begins where the account stopped on its server.
- **After a `pause` from anybody, nothing starts by itself:** `copying` becomes `held`. That is so for
  every `pause` that the player receives, also one that is rejected because nothing plays. A `resume`
  does not change it back. The same happens 15 minutes after the `play`. A pause from before the
  `play` does not count: somebody who pauses and then chooses a book wants to hear it. A pause, a
  `stop` or another `play` that the player receives while it still checks the `play` is later.
- The last choice wins. A `play` of anything else, or a `stop`, from any controller or from the owner's
  command line, ends the waiting, and the copy too unless it is complete. That `stop` is `accepted`
  also when nothing plays, as always. `seek`, `next`, `previous`, `resume`, a new
  [volume](player-volume.md), and [repeat and shuffle](player-modes.md) do not end it.
- A `play` of the same item while it is `copying` or `held` keeps its copy: the state is `copying`, and
  the 15 minutes begin again. When it is `ready`, a `play` starts it. When it has `failed`, a `play`
  tries again.
- `localplayer.command` also takes `{kind: "cancelPreparing"}`. It makes `preparing` null in
  every state, so it also puts away a `ready` or a `failed`, and leaves the music alone. If it is null
  already, it is rejected with `not_active`. Without this addition it is an
  `invalid_request`.
- `library_busy` then only means that too many calls wait for storage.
- A choice that was accepted stays, also if the controller that made it loses its connection or its
  right. Anyone else can end it.

Two rules of the local player extension have an exception here. A `play` can start long after its reply,
although a `play` otherwise never plays late. And the effect of a command with an unknown outcome can
come later than 60 seconds. So a client whose reply was lost reads `preparing` in the next snapshot. It
does not send the `play` again.

An identifier can be forgotten [like any other](local-player.md#identifiers). Each snapshot makes the one
in `preparing` the newest. If a `play` with it gets `not_found`, the client asks the user to browse again.
