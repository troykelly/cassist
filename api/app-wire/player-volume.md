# Volume of the player · v1 binding

An addition to the [local player extension](local-player.md). A paired client sees the volume of the
player and can set it. Without this addition, everything stays as the local player extension says.

## Negotiation

The client offers exactly one `Cassist-Player-Volume: 1` header beside `Cassist-Local-Player: 1`. An
engine that supports it, and echoes the other header, echoes exactly one. The rules for a missing,
duplicate or malformed offer or echo are [the same](local-player.md#negotiation). It is independent of
other additions. Only on a connection with both echoes does what follows apply.

## Snapshots

Every snapshot, in a watch result and in an event, has one more field, `volume`: a
[whole number from 0 to 100](player-volume.schema.json), also while nothing plays. It is the value that
was set, not a momentary one. A client that may only read sees it too.

## Command

`localplayer.command` also takes `{kind: "volume", percent}`, with a whole number from 0 to 100. It
needs the right to control, and is accepted also while nothing plays. Without this addition, and with
any other value, it is an `invalid_request`.

- 100 leaves the sound as it is. Below it, the scale follows hearing and not the amplitude: the
  amplitude is the cube of the share, so 50 gives an eighth. 0 is silent. A client shows the number, and
  derives nothing else from it.
- `accepted` means that the player has the value, not that it is heard yet. That takes about a third of
  a second, or more than half a second with speakers on the network, because sound that is already
  queued comes first.
- A change of the value causes an event. Changes within one second can come as one. Setting the value that it already has is `accepted` and
  causes none. It is no jump, and `trackInstance` stays the same.
- There is no mute. A client may set 0, and later the value that it had before.
- The value belongs to the player, not to a controller. It outlasts tracks, `stop`, and a restart of the
  player or of the computer. A player whose volume nobody has set starts at 50. One that does not
  know the value that was set starts at 35, until somebody sets another. In rare cases it is an older value: if
  the player could not save it, or with a restored state folder. Older versions of the player started at
  100 in all these cases. So a client must not rely on it to protect anybody's ears.

## Many values in a row

It counts as a command under the [limits](local-player.md#limits): one without a reply per controller.
Meanwhile every other command of that controller gets `rate_limited`, except `stop`. There is no limit
of its own, but on a fast network the replies alone are no brake, and the engine ends a connection
that sends [too many messages](local-player.md#limits). So while somebody drags a slider, a client

- has at most one volume command without a reply, and keeps only the newest value;
- sends at most 10 volume commands in any second, and always the last value in the end;
- sends that value after the reply, if it differs from the one sent last; and
- drops it after an [unknown outcome](local-player.md#unknown-outcomes) or a lost connection, and never
  sends it later. The next snapshot shows the volume.
