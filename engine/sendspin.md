# Sendspin

[Sendspin](https://github.com/Sendspin/spec) is an open protocol of the Open Home Foundation for music in several
rooms. Cassist is to speak it in both directions, as server and as client
([#383](https://github.com/troykelly/cassist/issues/383)). **So far there are its messages
([`wire`](src/sendspin/wire.rs)), and the clock of a client ([`clock`](src/sendspin/clock.rs)), the rules about who
may do what ([`rules`](src/sendspin/rules.rs)), the encryption
([`noise`](src/sendspin/noise.rs)), the course of a pairing ([`pairing`](src/sendspin/pairing.rs)), the
order of a connection ([`connection`](src/sendspin/connection.rs)), and the store for keys
([`store`](src/sendspin/store.rs)). Nothing in the engine uses them,** and nothing was tried with another program yet.

**Edition:** the specification at commit `ab78a8fbfb7d55c72010c25ccbffebe814371fed`, 24 December 2026. That is
1.0.0-rc2 and 36 changes. It is not final. Section numbers in the code are those of its README.

## The messages

- **Read strictly, written exactly.** What the specification calls a protocol error is a `Fault`, and its reader closes
  the connection. It names the field and what is wrong with it, never what the other side sent.
- **One description for each object,** in [`table.rs`](src/sendspin/wire/table.rs): its field, whether it can be missing,
  its type and its limits. Reading and writing both come from it, so names, types and what can be missing are the same.
  The same holds for the commands and for the list of messages of each side. **Limits are checked only on reading:** whoever
  makes a message must keep them.
- **No derived readers.** In this protocol `48000.0` is an integer, and `null` is never a value, not even for a field
  that can be left out. A key that comes twice, or an eleventh level, is an error.
- **Limits of our own,** as any device at home can send: 64 KiB for a message in JSON, checked before it is read, and
  1 MiB for any other. A number that is too large for JSON readers, such as `1e400`, closes the connection, even where the
  specification would ignore its field. So does a time that does not fit into 64 bits. Any other number without a range of
  its own becomes the nearest that fits, so it can be at the end of the range: never add to it without a look.
- **What has to be ignored is left out here,** without a look at what it holds: unknown messages, fields and codecs,
  objects of roles that are not active, commands that were not offered, late messages of a pairing that is over. So the
  reader is told what is active and offered (`Expect`).
- **A message of the wrong side** closes the connection. The specification does not say so in one sentence; it says that
  the rules on direction still hold for known messages.
- **Text of others** loses its control characters. It is still text of a stranger.
- **Ids, keys, secrets, names and titles** are not printed by `Debug`, and what holds raw messages has none.

Not checked here, because it needs what came before: whether a message may come now, whether an activation is allowed,
whether a format is in the list of the player, and the order of the parts of a picture.

## The clock of a client

A client asks its server for the time and works out the difference of the two clocks and their speeds, with the time
filter that the specification prescribes (its section 9.1), on `RawTime`.

- **Questions come in bursts of 8,** each after the answer to the one before. Only the quickest answer of a complete
  burst counts. The first five bursts begin one second apart, and later ones 9 seconds; 10 are allowed.
- **An answer that takes longer than 2 seconds** ends its burst without a result. A burst also ends before the next one
  would be late.
- **A new filter for each connection.** In the first 30 seconds its times can be wrong by some milliseconds, so nothing is
  "in sync" yet.
- **It cannot see a way that is always slower in one direction.** Such an error stays, at most half of the way there and
  back.
- **Tests:** the numbers of an independent implementation, aiosendspin 14.0.1, for the same measurements; made-up networks
  with a clock that is 60 millionths off; and numbers that no clock has. That says nothing about a real network.

## Who may do what

- **What a server may do** follows from the key of the connection, as the specification's table says. A client refuses
  an activation with the reason that fits.
- **Which server a client keeps,** if several want it: the one that plays before the one that pairs before an idle one, and
  never one whose pairing runs right now.
- **What Cassist uses on a device** is only what its owner allowed: nothing on an unknown one, no input without a yes of
  its own, and nothing at all if a paired device does not know the pairing any more.

## Encryption

Noise KKpsk2 with both ciphers, by the crate `snow`. The ciphers and the hash come from `ring`, which the engine has anyway,
and X25519 from `curve25519-dalek`, as `ring` has no lasting keys for it.

- **The server always begins,** whoever dialled. The messages in the clear go into the handshake byte by byte, so nobody can
  change them on the way.
- **A device that has lost its pairing** is noticed, and nobody goes on with it as if nothing had happened.
- **Keys can change** while the connection lasts, for example after a pairing.
- **A key that was made with another server** ends the handshake. That is no lost pairing.
- **One message that does not open ends the connection for good,** in both directions, as the specification demands.
- **After 2 to the power of 32 messages with AES** the connection ends, and a server is told half way that it is time for a new
  handshake. Our numbers are counted, so the standard would allow more; at 200 messages in a second this is 248 days.
- **The name of the key** goes encrypted, but before that key is in use. So whoever learns the private key of the device later
  can read which key was named. The specification accepts that. It must never go into the messages in the clear.
- **Our private keys are wiped when they are dropped,** the lasting ones and those for one handshake. The arithmetic can leave
  copies on the stack, and `snow` and `ring` do not wipe what they work out from the keys, such as those of the ciphers. The
  same in pairing: the hashes and the arithmetic leave traces in memory.
- **Tests:** both ciphers and all three kinds of keys, with both sides of our own. The specification publishes numbers only for
  the names of keys. In a review, an independent program in Python also came to the same keys with both sides, in the first
  handshake. A released program has to show the rest.

## Pairing

Both sides, in all three ways, as state machines, and the cryptography behind a trait of its own
([`cpace`](src/sendspin/pairing/cpace.rs)): CPace over Curve25519 with SHA-512, draft 21. It is our own code, as no crate has
exactly that, on the arithmetic of `crypto-bigint` and `curve25519-dalek`. No branch and no index in it depends on the code,
but nobody has measured its time. **Tests:** the numbers of the draft step by step, its points that must be refused, the map to
the curve against a simple one, both published pairing tokens, and whole pairings with the right code, a wrong one, and
somebody in between. Also the numbers of an independent program in Python, written for a review after the same texts: that
shows our reading twice, but no released program yet.

- **The key leaves a device only sealed,** and only after the server has proven that it knows the code. Nobody in between
  gets it: each connection has another hash, which goes into the proof.
- **Guessing is limited:** 20 rounds with a code that the device makes, 5 tries with one that never changes, and then only
  after somebody opens a new window at the device. Whoever cancels at the device closes the window. A pairing never touches
  a window that was opened after its own.
- **Refused:** a key that everybody knows, a device that changes its part of the code after it saw ours, and answers in the
  wrong order. Late answers to an old pairing are left out.

## The order of a connection

Which message may come and go at which moment, for both sides: the beginning, a new handshake, streams and sources. One
test lets two honest sides act at random, with messages that cross: neither may ever find a fault in the other.

- **Each start of a source opens one stream at most,** and there is no second start while the first one counts. A stop
  ends that, but not what the device may still do: after start, stop and start again, it may open two streams, and the
  sound of both is used. **A source that was never asked** closes the connection. After a stop, its sound can still be on
  its way, so that is no fault, but it is marked to be thrown away. How long a source may go on so is not decided here:
  that needs a clock.
- **A client can refuse a pairing,** and its answer can get lost. So an activation with a pairing changes nothing else: no
  roles, and not whether something plays. Whatever has to change goes into one before it.

## The store for keys

`sendspin.json`, in the closed folder beside the key of the engine: the key of our server, the devices that the owner has
allowed or paired, and for each client of ours its key and its servers.

- **Never a new key where one was,** as every device would have to be paired again. A mark in the ordinary settings tells
  whether there was one, and beside which key of the engine: with another one, the owner has begun anew. The order is: the
  key on the disk, then the mark, then the first use. Without file and without a sure "never", only the owner can begin anew.
- **What cannot be read is never written over:** damaged, newer, or not reached.
- **All or nothing:** a change that cannot be saved did not happen.
