# Sendspin

[Sendspin](https://github.com/Sendspin/spec) is an open protocol of the Open Home Foundation for music in several
rooms. Cassist is to speak it in both directions, as server and as client
([#383](https://github.com/troykelly/cassist/issues/383)). **So far there are only its messages, in
[`engine/src/sendspin/wire`](src/sendspin/wire.rs). Nothing in the engine uses them,** and nothing was tried with another
program yet.

**Edition:** the specification at commit `ab78a8fbfb7d55c72010c25ccbffebe814371fed`, 24 December 2026. That is
1.0.0-rc2 and 36 changes. It is not final. Section numbers in the code are those of its README.

## The messages

- **Read strictly, written exactly.** What the specification calls a protocol error is a `Fault`, and its reader closes
  the connection. It names the field and what is wrong with it, never what the other side sent.
- **One description for each object,** in [`table.rs`](src/sendspin/wire/table.rs): its field, whether it can be missing,
  its type and its limits. Reading and writing both come from it, so they cannot differ. The same holds for the commands
  and for the list of messages of each side.
- **No derived readers.** In this protocol `48000.0` is an integer, and `null` is never a value, not even for a field
  that can be left out. A key that comes twice, or an eleventh level, is an error.
- **What has to be ignored is left out here,** without a look at what it holds: unknown messages, fields and codecs,
  objects of roles that are not active, commands that were not offered, late messages of a pairing that is over. So the
  reader is told what is active and offered (`Expect`).
- **A message of the wrong side** closes the connection. The specification does not say so in one sentence; it says that
  the rules on direction still hold for known messages.
- **Text of others** loses its control characters. It is still text of a stranger.
- **Ids, keys and secrets** are not printed by `Debug`. Nor is the hardware address in `client/hello`.

Not checked here, because it needs what came before: whether a message may come now, whether an activation is allowed,
whether a format is in the list of the player, and the order of the parts of a picture.
