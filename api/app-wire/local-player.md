# Optional direct local player · v1 binding

This extends the [app WebSocket protocol](README.md) so that a paired client, such
as Home Assistant, can browse, watch and control the engine's private
[local player](../../docs/local-player.md). It is a contract with offline tests.
The [LAN service](../../engine/lan-service.md#player-controllers) echoes its header. See
also the [known gaps](#known-gaps).

The [schema](local-player.schema.json) defines every message. The
[examples](local-player.examples.json) hold valid and invalid frames for each.

**Privacy:** a client with the local-player right sees the names of folders and
playable files in the player's library, and what is playing. Names can be personal.
Whoever grants the right must be told this first. Clients and engines must not put
titles or identifiers in logs, diagnostics or telemetry.

## Why this is not a v1 session

The [v1 API](../v1/README.md) has no autonomous queue advance. The player goes from
file to file by itself. Both rules hold, because they govern different things:

- A v1 session is shared state that controllers edit with conditional commands. If
  its queue moved by itself, a move could race with an edit made against an older
  revision. So v1 forbids it.
- The player's queue cannot be edited. It is the list of files in one folder, read
  once by `play`. It has no session ID, entry IDs, revision or ETag, so there is no
  conditional edit to race with. The one command that depends on which track is
  playing is `seek`, and it names the [track instance](#track-instance).

The player never appears as a v1 session, and v1 or `session.*` operations never act
on it. This binding must not be used to add autonomous advance to v1.

## Negotiation

The client offers exactly one `Cassist-Local-Player: 1` header on the existing
upgrade. A supporting engine echoes exactly one. Header names are case-insensitive
and the value must be exactly `1`.

- A missing, duplicate or malformed offer or echo does not negotiate the extension.
  It does not fail an otherwise valid upgrade.
- Only a pinned, authenticated `direct_tls` connection can negotiate it. A relay
  never offers, echoes or forwards it. There is no HTTP or cloud fallback.
- The echo means that the engine knows this version. It must not depend on whether a
  player is running or whether this client may use it. There is no capability field.
- The extension is independent of `Cassist-Session-Watch`. By itself it enables the
  `watchEvent`, `watchEnd`, `watchAck` and `watchClose` envelopes for a player watch.
- An engine that echoes the header announces `maxInFlight: 4`: one browse, one command,
  one `stop` and one other request, such as a watch. It keeps the place for `stop` free
  of everything else, so nothing slow can block it.

## Rights

Trusted local administration grants the **local-player right** to one controller,
as part of its access list. No other right implies it: not a valid bearer, an empty
access list, a library account, the local WAVE right or `control` permission.

| Controller | Watch and browse | Command |
| --- | --- | --- |
| Without the right | `not_found` | `not_found` |
| With the right and `read` permission | Yes | `forbidden` |
| With the right and `control` permission | Yes | Yes |

An engine without a configured player also answers `not_found`, so the answer does
not reveal whether a player exists. With the right, a configured player that is not
running gives `unavailable`. The checks run in this order: negotiation
(`capability_unsupported`), body (`invalid_request`), right (`not_found`), permission
(`forbidden`), then everything else.

## Watch

`localplayer.watch` takes `{}`. Its result is
`{watchId, sequence: 0, snapshot}`. Each later change sends a `watchEvent` with a
complete new snapshot. The [session watch rules](session-watch.md#register-and-publish)
apply unchanged to registration, sequence numbers, acknowledgement, the 10 second
acknowledgement limit, coalescing to one event per second, and `watchClose`. One
player watch is allowed per connection. At most
[eight connections](#connections-and-vanished-clients) of an engine can have a watch, and
the existing limit of four watches per controller also applies. Excess gets
`rate_limited`.

| Field | Meaning |
| --- | --- |
| `state` | `stopped`, `playing`, `paused` or `failed` |
| `controlAllowed` | `true` only if this controller may command. A hint, not authority |
| `track` | Null when there is none. Otherwise the five fields below |
| `track.trackInstance` | Which playback this is: see [Track instance](#track-instance) |
| `track.title` | File name without its folder or extension |
| `track.positionMs` | Position rendered when sampled. It stays at 7 days if a track is longer |
| `track.sampleAgeMs` | Age of that sample when the message was serialized, on the engine's monotonic clock |
| `track.durationMs` | Duration the file states. Null if it states none, if it is not read yet, or if it is longer than 7 days. It can arrive in a later event |
| `queue` | Null for a single file. Otherwise `position` from 1, `length`, and `truncated` if the folder holds more files than the queue |
| `skipped` | Null if nothing was skipped. Otherwise `count`, and the `lastTitle` tried with its `lastError` |
| `error` | An [error name](#player-error-names) when `state` is `failed`, otherwise null |

All fields are always present. `queue` and `skipped` have the meaning and lifetime
that [player status](../../docs/local-player.md#use) gives them. So `skipped` can
remain after a folder ends.

**What causes an event.** A change of any field except `positionMs` and
`sampleAgeMs` does. So does a **jump**: anything that makes the position differ from
what a client would estimate. The jumps are:

- a `seek` that the player took, from any client;
- a pause or a resume that took effect, even if the other one followed before the next
  snapshot, so that `state` looks unchanged; and
- while playing, a rendered position more than 1 second ahead of or behind the one
  [expected](#what-the-player-must-signal) since the last jump. This covers a wait for
  storage or decoding, short pauses of the output, and slow drift. It is noticed only
  when content is rendered, so a long wait causes one event, at its end.

The passing of time never causes an event, and neither does steady progress. No field
reports a jump: the new snapshot, with its new position, is the message. When the
engine compares snapshots it leaves out `positionMs` and `sampleAgeMs`, but counts any
jump since the last snapshot of this watch as a change. It reads the count of jumps in
the same step as the snapshot, so that none falls between two snapshots.

**Sampling.** The engine takes the position when it captures a snapshot for sending,
also while the player waits for content and the position stands still. `sampleAgeMs` is at most 5,000.
If a snapshot would be older when it is serialized, the engine captures a new one. It
must not send a smaller age than the true one.

**Showing progress.** While `state` is `playing`, a client may estimate the position
as `positionMs + sampleAgeMs` plus the time since it received the message, on its own
monotonic clock and no further than a known duration. In any other state the position
stands still. This is only an estimate. While the player waits for a file or for
decoding, which can take 5 minutes after a far seek in an MP3 file, the estimate runs
ahead. The next event corrects it: when content returns, or when the state changes, for
example to `failed` or by a pause. Until then there is none. Never poll or register again to
refresh the position.

**How far off an estimate can be.** While content advances, the position in the engine
can differ by up to 2 seconds from what the latest snapshot leads to: that snapshot
could be 1 second off one way, and the position now 1 second off the other. To this add
the network delay of the snapshot, which the client cannot measure, the wait of up to 1
second for coalescing, any wait for an acknowledgement, and the drift between the two
clocks. During a wait for content there is no limit. No accuracy beyond this is claimed.

**Presentation is not claimed.** The position counts audio that the engine rendered,
not audio that was heard. No field confirms sound, or that a pause is audible.

### Track instance

`trackInstance` is a whole number from 1 to 2^53 − 1. It rises whenever a different
playback of a track starts, and is never reused within one `engineInstance`, even if
the player itself is started again.

- It rises on `play`, `next` and `previous`, when the queue moves on by itself, and
  when a bad file is skipped. It rises even if the same file starts again.
- It stays the same through `pause`, `resume`, `seek` and failure, and while a file
  that is already shown is being opened.
- It may rise by more than 1. The size of a step has no meaning.

### Malformed messages

There is one rule for every message from the engine that breaks this contract, such as
an unknown field, an incoherent snapshot or a gap in the sequence. The client does not
use or acknowledge it. It closes the connection, drops all player state, treats any
unanswered command as unknown, and may [reconnect](#reconnection) after the usual
delay. A duplicate or older event is not malformed; the client ignores it.

Such a message can mean that the engine is newer. If it comes before the watch is live,
or a second time before a watch has been live for 60 seconds, trying again soon does not
help. The client then says that both sides need an update, and waits at least 15 minutes
before the next attempt, with the same random part, so that it finds an updated engine.
An attempt that reaches no engine leads back to the usual delays.

### End of a watch

| `watchEnd` code | Cause | Client |
| --- | --- | --- |
| `resync_required` | Late acknowledgement, sequence error or lost state | Register again, following the [delays](#reconnection) |
| `unavailable` | The player stopped for good, or limits prevent progress | The same |
| `not_found` | The right no longer applies | Drop all player data; wait for the user |

## Commands

`localplayer.command` takes one closed object:

| Body | Effect, as defined for [the player](../../docs/local-player.md#folders) |
| --- | --- |
| `{kind: "play", id}` | Plays one file, or the files of one folder |
| `{kind: "pause"}`, `{kind: "resume"}` | Pauses or resumes |
| `{kind: "next"}`, `{kind: "previous"}` | Changes track. `next` on the last file ends playback |
| `{kind: "stop"}` | Stops, and clears the queue and skips. Also accepted when nothing is playing |
| `{kind: "seek", positionMs, trackInstance}` | Moves within that track instance |

A `play` of a folder begins with its first file. A book or an episode from a music server is
the exception: it begins where the owner's account stopped on that server, which can be in a
later file. The snapshot then shows that file and position. Nothing is written to the server.

The player compares `trackInstance` in the same step that performs the seek. A
comparison made earlier could be out of date. A mismatch is rejected with
`stale_track` and changes nothing. If several reasons apply to a seek, the first of
`invalid_position`, `not_active` and `stale_track` is given. So a seek after the music
has ended gets `not_active`, whatever instance it names.

### Outcomes

| Result | Meaning |
| --- | --- |
| `{outcome: "accepted"}` | The player took the command. A file may still fail to open or decode, and nothing is claimed about sound |
| `{outcome: "rejected", reason}` | The command had no effect |
| `{outcome: "unknown"}` | It may have taken effect, or may still do so |
| Base `error` | The command never reached the player. Only a [`stop`](#stop) can still have dropped a waiting `play` |

The fixed reasons are:

| Reason | Meaning |
| --- | --- |
| `not_active` | Nothing is playing or paused |
| `stale_track` | The seek names another track instance |
| `invalid_position` | The player refused the position |
| `not_found` | The identifier is unknown or expired, or its file or folder is gone |
| `permission_denied` | The engine's own user may not read it |
| `not_a_regular_file`, `unsupported_type` | It is no longer something the player plays |
| `nothing_playable` | The folder has no playable file |
| `library_busy` | Too many calls are waiting for storage, or the item must first be copied from a music server. The engine then copies it after this reply, unless it is already copying another item. Nothing plays by itself later: the user has to ask again. [An addition](player-preparing.md) changes that |
| `library_io` | Storage failed |
| `unsupported_kernel` | The engine's host lacks a needed kernel feature |

**Handover** is the moment when the engine gives the command to the player. Right
before it the engine checks, as one step with revocation, that the connection,
bearer, right and permission are current, that the request was not cancelled, and
that at least 500 ms of its deadline are left. If there has been no handover when less
than 500 ms are left, the engine replies `deadline_exceeded` **at that point**, and not
only at the deadline. So the client learns in time that the player was given nothing. A
command with a `timeoutMs` below 500 always gets this reply. After handover nothing can
be undone:

- Before handover, a failure is an `error` or a rejection. A `play` that is given up
  while waiting for storage gets `deadline_exceeded` or `cancelled` and is dropped. It
  never plays late, except as [Items that are copied before they play](player-preparing.md)
  says, if that was negotiated. If the engine cannot tell whether handover happened, it
  sends `unknown`.
- If the player's queue is full, the player refuses the command in the handover step and
  never runs it. That is no handover: the reply is the error `rate_limited`. It cannot
  happen to a `stop`, which has a place of its own.
- After handover, the engine sends `accepted`, `rejected` or `unknown`, and never an
  `error`. If the player has not answered 250 ms before the deadline, the engine sends
  `unknown`. `cancel` has no effect.

Replies and events are independent and can arrive in either order. `accepted` does not
update the snapshot: a client shows what the latest snapshot says, and does not take
an event as the answer to a command.

### Cancelling a command

In the base protocol a cancelled request may stay unanswered, and the client drops any
reply to it. **`localplayer.command` is an exception.** While the connection and the
controller's authority last, the engine sends exactly one final reply to every
`localplayer.command`, cancelled or not. The client keeps a cancelled command pending
and uses that reply:

- `cancelled` means that the command was stopped before handover and had no effect. The
  one exception is a cancelled `stop`: it can already have [dropped](#stop) a waiting
  `play`.
- Any other reply means what it always means. The cancel came too late, or the command
  had already ended.
- No reply by the original deadline means unknown.

`localplayer.watch` and `localplayer.browse` follow the base rule.

### Stop

`stop` does not wait for a `play` and is never refused because of one. As soon as a
`stop` passes the checks of negotiation, body, right and permission, the engine drops
every `play` that has not been handed over and that

- comes from the same controller, and
- has a lower request ID on the same connection, or came over an earlier connection.

A dropped `play` never reaches the player. Its reply is the error `cancelled`, even
though the client did not cancel it. The replies to the `stop` and the `play` can arrive
in either order. If a `play` was already handed over, the player takes the `stop` after it.

The drop comes first and stands on its own. It is not undone if the `stop` itself is
then cancelled, runs out of time or exceeds the four requests in progress that a
connection may have. That limit is the only one that can refuse a `stop`.

A second `stop` drops waiting plays in the same way, even while the first is unanswered.
It is handed over once the player has answered the first, or gets `deadline_exceeded` if
that takes too long.

**A `stop` never ends a newer command of the same controller.** Any command other than
`stop` gets `rate_limited` while an earlier command of that controller, including a
`stop`, is still waiting or has not been answered by the player. So no `play` can get
ahead of a waiting `stop`, and the commands of one controller reach the player in the
order they were sent. The engine needs no queue for this. A client that wants to play
something after a `stop` waits for the reply to the `stop` first.

**One controller's `stop` does not drop another controller's waiting `play`.** That
`play` can still start after the `stop`, and so can one from the command line. A user
who then hears music has to stop it again.

The client need not cancel anything before it sends `stop`.

### Unknown outcomes

The client also treats a lost, late or malformed reply, and a lost connection, as an
unknown outcome. **An unknown command is never sent again**, by client or engine, on
this or another connection. The client reads the status instead: it closes its watch if
it has one and registers a new one, once and without delay, for a fresh snapshot. If the
connection was lost, the [reconnection rules](#reconnection) and their delays apply
instead. The fresh snapshot shows the present state. It does not prove what became of the command, which
may still take effect and then causes an event.

After an unknown outcome the client shows the uncertainty and is **blocked**. While it is
blocked, a command needs that fresh snapshot and a **new explicit decision**. A user's
own `stop` is exempt from the snapshot: it can be sent at once, because stopping is safe
in any state.

- A user action is a new decision.
- An automation is one only if its trigger has nothing to do with this player, such as
  a time or a door. This is an [exception](#exceptions-in-older-documents) for this player.
- An automation is not one if it was triggered by that snapshot, by any player state or
  availability that follows from the unknown command, or by the reconnection. That
  would be an automatic retry.
- If the client cannot tell what triggered a call, it is **not** a new decision, and the
  client refuses it. It must not keep a refused call to send it later.

**The block ends by itself**, so that an unattended home does not stay blocked. It ends
once the client **has received the fresh snapshot** and one of these is true:

- A command that was allowed during the block, and sent after the unknown one, has got
  `accepted`. If that was a user's `stop` sent before the snapshot arrived, the block
  ends when the snapshot does. No other reply ends it, because a rejection or an error can come from the
  engine without reaching the player.
- **60 seconds** have passed since the client received the fresh snapshot, its watch has
  stayed live, and it has sent no command in that time. A new snapshot after a lost
  watch, or a command sent, starts the 60 seconds again.

Then calls of unknown origin are allowed again. Another unknown outcome starts a new
block. A client that restarted, and cannot tell whether a command was left without a
reply, starts blocked.

Why this is safe:

- **No double effect.** The engine hands over no further command of this controller,
  except one `stop`, until the player itself has answered every earlier one, including an
  earlier `stop`. This holds after the engine has sent `unknown`, and across reconnects.
  If the player hangs for longer than 60 seconds, a new command gets `rate_limited` and
  is not added behind the old one.
- **`accepted` proves the order.** The player takes commands one at a time in the order
  of handover. So the unknown command has run by then, or never will: a `stop` drops a
  `play` that is still waiting, and a lost connection drops anything not handed over.
- **60 seconds outlast the effects of the unknown command.** The engine read that command
  before it sent the fresh snapshot, or lost it with the old connection. From then on it
  takes at most 5 seconds until handover. The player then needs at most 10 steps: its
  current work and 9 waiting commands, of which the unknown command is one. No more can
  wait: at most 4 are not a `stop`, and a `stop` directly behind a waiting `stop` shares
  its place. Each step takes up to 3 seconds, if all three helper programs have to be
  killed. The event can then wait 1 second for coalescing and 10 seconds for an
  acknowledgement. That is 46 seconds, and the rest is margin. So an automation
  triggered by the command taking effect still meets the block.

Two kinds of event can still come after the block has ended, and can then trigger an
automation:

- the effect itself, if storage blocks the player's own thread for longer; and
- later consequences of the command, at any time. For example, a `play` that was taken
  can change to `failed` or skip a file long afterwards, when a slow file gives no audio.

Such an automation reacts to a real change, as it would without the unknown outcome. The
unknown command still takes effect at most once.

The rule is the same for all commands. `pause` or `stop` could safely be allowed earlier,
but repeating `play` starts a track again and a late `resume` can undo a pause.

There is no idempotency key, because nothing is ever replayed. Commands from several
clients, and from the command line, take effect in the order the player receives
them. A `next` sent just as a track ends can therefore skip one track more than meant.

## Browse

`localplayer.browse` takes `{id?, cursor?}` and lists one folder. Without `id` it
lists the library root. `cursor` continues a listing and needs the `id` of the same
folder. The result is `{id, title, items, nextCursor, truncated}`:

- `id` and `title` are the folder's own. The title of the root is null. The root can
  be played with its `id`.
- `items` has at most 64 folders and playable files, each `{id, kind, title}` with
  `kind` `folder` or `track`. They are mixed, in the order the player uses for a
  folder: numbers by value and letters without regard to case.
- `nextCursor` is null on the last page. A page with a cursor is never empty.
- `truncated` is `true` on every page if the folder has more entries than the
  [limits](#limits) allow. What is missing can then be any part of the folder.

The engine can also list a music server as a folder. Titles there are the server's own. The
engine makes one name of each: it replaces or removes what a file name could not have, and
cuts it if it is too long.

Any other title is one name: a folder's name, or a file's without its extension. A title is
untrusted text to display, not markup, and need not be unique. The player already
leaves out names that are not UTF-8, or that contain control or text-direction
characters. No message or error contains a path, and a client must not build one from
titles.

### Identifiers

An identifier is 128 random bits in unpadded base64url. It stands for a name in the
library, not for the contents of a file. It carries no meaning and grants nothing.

- It belongs to one controller and one run of the player. It survives a reconnect
  within that run, unless it was forgotten meanwhile. For anyone else, and after a restart, it is unknown. Clients must
  not store it, for example in an automation.
- The engine keeps at most 4,096 per controller. When full, it forgets the one that
  this controller has not received or used for longest. An entry keeps its identifier
  until it is forgotten. All of them go when the controller is revoked or expires.
- The stored names take at most 2 MiB per controller. The engine stores a folder's path
  once, not with each item, and forgets identifiers sooner if this limit is reached.
- Identifiers are kept for at most nine controllers, one for each connection, and take at
  most 12 MiB for all of them. To make room, the engine first forgets those of a
  controller without a connection, longest unused first. If that is not enough, connected
  controllers lose the ones that they have not received or used for longest, but not from
  the newest 1 MiB of each. So each keeps at least the whole list that it received last,
  unless it has used many older ones since. The limits of 1 MiB and 12 MiB include
  the engine's own memory for each identifier.
- So other controllers never make a browse fail with `unavailable`. They can only make an
  older identifier unknown.
- An unknown or forgotten identifier gets `not_found`, exactly like a missing file. So
  does one whose file has become a folder, or the reverse. The client can browse again
  from the root. It must not guess another item to play.

### Pages

The engine reads a folder once, for the first page, and holds that list for the later
pages. So pages never mix two states of a folder, and items are neither repeated nor
lost between them. If the folder changes meanwhile, the pages do not show it: a new
file is missing, and playing a removed one gets `not_found`. To see the change, browse
again without a cursor.

Each connection has at most one held list, of at most 320 KiB. It counts towards the
base payload budget of 512 KiB for the connection, which two lists would exceed. It
ends:

- when a browse without a cursor is **admitted**, before any storage is read. Admitted
  means that it passed the checks of negotiation, body and right, and was not refused
  with `rate_limited`. So the old cursors are lost even if that browse then fails;
- 5 minutes after its first page; or
- when the connection ends.

Its cursors then get `cursor_expired`, and so does a cursor that is unknown or names
another folder. The client drops the pages it has and may start again when the user
asks. A cursor can be used again while it is valid and gives the same page.

**A client must fetch the pages of a folder in one serialized run:** one page after the
other, to the last one it wants, before it browses anything else. An integration that
serves several users or dashboards over its one connection must queue their browsing.
Otherwise each new folder ends the cursors of the one before. A folder has at most 16
pages.

**A client must also pace its browse requests:** at most 16 in any second, over all folders
and users of its connection. Above 24 the engine answers `rate_limited`. That does not end
the held list, so the client can wait for `retryAfterMs` and ask for the same page again,
once. If that is refused too, it stops until the user asks. The engine counts in fixed
seconds of its own and allows more than 16, because a network can deliver messages closer
together than they were sent.

**More than 32 messages of any kind in one second end the connection.** Acknowledgements,
cancels, refused requests and WebSocket pings count too. So a client sends at most 24
messages of all kinds in any second, apart from a `stop`, which it never holds back. The
engine sends no close frame and does not carry out the message that exceeds the limit. For
the client this is a lost connection: unanswered commands are [unknown](#unknown-outcomes),
and it may reconnect only under the [reconnection rules](#reconnection).

Browse uses only the codes `invalid_request`, `capability_unsupported`, `not_found`, `cursor_expired`, `rate_limited`, `unavailable`, `deadline_exceeded` and `cancelled`.

## Slow or hung storage

A blocked filesystem call cannot be cancelled. When a request ends first, the engine
abandons the call, drops its late answer, and keeps counting it until it returns.

- A controller has at most one browse and one `play` waiting for storage, including
  abandoned ones, across reconnects. Another gets `rate_limited`. The player's own
  limit of four storage calls also applies.
- Storage is never read while the engine holds an authority lock or on the render
  path, nor to answer a watch, a cursor or any command other than `play`.
- So [`stop`](#stop) never waits for storage. It waits only for an earlier `stop` of the
  same controller, and for the player to take it. The other commands do not wait for
  storage either, but get `rate_limited` while an earlier command of the same controller
  is unanswered.
- A browse that was abandoned keeps no list and issues no identifiers.
- If storage blocks the player's own thread, commands become `unknown`.

A folder that takes longer to read than the request deadline cannot be browsed.

## Limits

The [base bounds](README.md#bounds-and-lifecycle) apply. In addition:

| Limit | Value |
| --- | --- |
| Items in one page | 64 |
| Entries listed for one folder | 1,024 of at most 16,384 examined |
| Files in one queue | 1,024 |
| Title | 255 UTF-8 bytes |
| Snapshot message | 4 KiB |
| Request deadline | `timeoutMs`, 1 to 5,000 ms; clients should use 5,000 for `play` and browse |
| Requests in progress per connection | One browse, one command, one `stop` and one other, which can be a second `stop`; excess gets `rate_limited` |
| Browse requests, further pages included | A client sends at most 16 in any second. The engine refuses more than 24 with `rate_limited` |
| Messages of a client, of all kinds | A client sends at most 24 in any second, apart from a `stop`. More than 32 end the connection, without a close frame |
| Commands handed over and unanswered per controller | One command and, after it, one `stop`. They count until the player itself answers, also after `unknown` and across reconnects. Meanwhile a further `stop` waits, and any other command gets `rate_limited` |
| Block after an unknown outcome | Ends after 60 seconds at the latest if the watch stays live and no command is sent |
| Time left at handover | 500 ms or more |
| Identifiers | 4,096 per controller, for nine controllers, and 12 MiB in total |
| Names stored with identifiers | 2 MiB per controller |
| App connections | 9 per engine, at most 8 of them with a watch of any kind |
| Held lists | One per connection, 320 KiB, for 5 minutes |

All numbers are plain unsigned decimal integers, without fraction or exponent. A
longer name is left out of listings and queues.

The JSON Schema cannot express some rules, and receivers check these too: the title
limit in bytes, `position` not above `length`, `count` not above `length` while a queue
is shown, and identifiers in a page that differ from each other and the folder's own.

## Errors

### Player error names

This table covers every error name in the player today. **Unknown** in the command
column is the outcome. "Never" means that the name belongs to the command-line
client, the private socket or startup, and must not reach the wire.

| Name | Command | Browse | In a snapshot |
| --- | --- | --- | --- |
| `player_busy` | full queue: error `rate_limited`; no answer yet: **unknown** | `unavailable` | never |
| `timed_out` | **unknown** | `unavailable` | never |
| `player_unavailable`, `server_io` | **unknown** | `unavailable` | never |
| `shutting_down` | error `unavailable` | `unavailable` | never |
| `source_unavailable`, `source_no_space` | never | never | never |
| `not_active` | rejected `not_active` | never | never |
| `invalid_position` | rejected `invalid_position` | never | never |
| `track_changed` | rejected `stale_track` | never | never |
| `nothing_playable` | rejected `nothing_playable` | never | never |
| `library_busy` | rejected `library_busy` | `rate_limited` | never |
| `library_io` | rejected `library_io` | `unavailable` | same name |
| `not_found` | rejected `not_found` | `not_found` | same name |
| `path_refused` | rejected `not_found` | `not_found` | same name |
| `permission_denied` | rejected `permission_denied` | `not_found` | same name |
| `not_a_regular_file` | rejected `not_a_regular_file` | `not_found` | same name |
| `unsupported_type` | rejected `unsupported_type` | `not_found` | same name |
| `unsupported_kernel` | rejected `unsupported_kernel` | `unavailable` | same name |
| `decoder_failed`, `decoder_unavailable` | never | never | same name |
| `output_failed`, `output_unavailable` | never | never | same name |
| `output_limits` | never | never | `output_unavailable` |
| `internal` | **unknown** | `unavailable` | same name |
| `list_truncated` | never | no error; sets `truncated` | never |
| `malformed_request`, `request_too_large`, `request_timed_out` | never | never | never |
| `invalid_arguments`, `invalid_response`, `client_io`, `busy`, `player_starting`, `not_running`, `wrong_user` | never | never | never |
| `already_running`, `library_unavailable`, `source_cache_unavailable`, `unsupported_device`, `shutdown_incomplete` | never | never | never |
| `runtime_directory_missing`, `runtime_directory_refused`, `socket_refused`, `socket_unavailable`, `user_unavailable` | never | never | never |
| `lan_address_invalid`, `lan_address_not_private`, `lan_port_refused` | never | never | never |
| `announce_card_unknown`, `announce_failed`, `announce_needs_ipv4`, `announce_needs_lan_address`, `announce_not_on_loopback`, `announce_several_addresses` | never | never | never |
| `speakers_address_refused`, `speakers_or_device`, `speakers_unavailable` | never | never | never |
| `lan_listener_ambiguous`, `lan_listener_missing`, `lan_listener_unknown`, `lan_unavailable` | never | never | never |
| `lan_listener_invalid`, `lan_listener_not_passed` | never | never | never |
| `lan_player_not_offered` | never | never | never |
| `lan_no_thread`, `pairing_authority_unavailable`, `pairing_right_not_storable` | never | never | never |
| `state_directory_missing`, `state_directory_refused`, `state_option_missing` | never | never | never |
| `identity_clock_wrong`, `identity_failed`, `identity_in_use`, `identity_no_space`, `identity_unavailable` | never | never | never |
| `identity_key_damaged`, `identity_key_missing`, `identity_unsafe_directory`, `identity_unsafe_file` | never | never | never |
| `lan_address_missing`, `lan_storage_slow`, `lan_listener_failed`, `lan_port_in_use`, `lan_process_not_protected`, `lan_service_ended` | never | never | never |
| `lan_failed`, `lan_off`, `lan_starting` | never | never | never |
| `pairing_store_damaged`, `pairing_store_in_use`, `pairing_store_invalid_identity`, `pairing_store_other_identity`, `pairing_store_too_large` | never | never | never |
| `pairing_store_unavailable`, `pairing_store_unsafe_directory`, `pairing_store_unsafe_file`, `pairing_store_unsupported_version`, `pairing_stored_clock_ahead` | never | never | never |
| `pairing_capacity`, `pairing_clock_ahead`, `pairing_failed`, `pairing_no_place`, `pairing_now`, `not_first_setup`, `pairing_save_failed` | never | never | never |
| `pairing_save_invalid`, `pairing_save_no_space`, `pairing_save_too_large`, `pairing_save_unknown` | never | never | never |
| `certificate_renewing`, `clock_behind`, `clock_not_set`, `restart_needed`, `save_failed`, `storage_full` | never | never | never |
| `storage_slow`, `unsaved_removal`, `owner_not_confirmed`, `state_directory_not_closed`, `lan_helpers_not_protected` | never | never | never |
| `state_directory_entered`, `state_directory_not_ready`, `state_directory_opened`, `state_directory_unclear`, `state_directory_check_slow`, `lan_sound_not_direct` | never | never | never |
| `confirmation_unavailable`, `lan_lock_unavailable` | never | never | never |
| `decoder_limits`, `lan_helpers_slow`, `lan_helpers_unclear`, `lan_key_unprotected` | never | never | never |
| `backup_file_damaged`, `backup_file_newer`, `backup_file_unknown`, `restore_key_exists`, `restore_other_begun`, `restore_pairings_present`, `restore_unfinished` | never | never | never |
| `backup_disk_failed`, `backup_disk_full`, `backup_disk_without_modes`, `backup_file_exists`, `backup_folder_missing` | never | never | never |
| `backup_folder_refused`, `backup_not_made`, `backup_pairings_not_saved`, `backup_spool_failed`, `backup_spool_not_in_memory` | never | never | never |
| `backup_disk_in_memory`, `backup_file_missing`, `backup_file_unreadable`, `backup_inside_state`, `restore_clock_wrong`, `restore_folder_not_empty`, `backup_not_noted` | never | never | never |
| `backup_pairings_damaged`, `backup_pairings_newer` | never | never | never |
| `address_changed`, `identity_key_created`, `lan_service_failed`, `pairing_directory_in_use`, `pairing_save_unconfirmed` | never | never | never |

`player_busy` has two meanings, which the name alone does not tell apart. The player's
interface inside the engine process does: it refuses a command at once when the queue is
full, and reports a late answer separately. An engine that has only the name must treat
it as unknown. `player_unavailable` and
`server_io` can also follow a handover. A name that arrives where the table says
"never", or that is new, is an engine fault: it becomes unknown for a command,
`unavailable` for browse and `internal` in a snapshot.

A browse never answers `forbidden` for a file that the engine cannot read, because
that code is about the client's own permission. `retryAfterMs` accompanies
`rate_limited` and `unavailable` as usual. It never permits repeating a command.

## Revocation and expiry

Revocation, expiry and replacement of the binding close the connection without
protected data, as in the base protocol. They do not stop the music.

| Moment | Effect |
| --- | --- |
| Idle watch, or an event waiting to be sent | Nothing more is sent; the connection closes |
| Browse waiting for storage | The late listing is dropped; no identifier is issued |
| `play` waiting for storage, or any command before handover | Dropped; it never reaches the player |
| Command after handover | It may take effect. No reply is sent; the client treats it as unknown |
| Writing any reply or event | Authority is checked again before each write; the connection closes |

The controller's identifiers, held list and watch are discarded. A client that loses
its authority clears titles and identifiers and disables its controls.

## Connections and vanished clients

A controller has one connection. While it is registered, another upgrade gets the
[existing `429`](README.md#authenticated-binding-before-hello) with `Retry-After`.
A new connection never takes over from an old one, because two clients that shared a
credential would then disconnect each other forever. But if the old connection
negotiated this extension, the refused attempt makes the engine send it one WebSocket ping,
at most every 10 seconds. If no complete message arrives from it within 3 seconds, the
engine closes the old connection, and the next attempt gets in. So a client that lost its
network is normally back with its second attempt that reaches the engine, also where the
network itself still answers for the old connection. Every client must
[answer a ping](https://www.rfc-editor.org/rfc/rfc6455#section-5.5.2), and must accept
eight in 60 seconds.

An engine has places for nine connections, and at most eight of them can have a watch,
of the player or of [sessions](session-watch.md). A further watch gets `rate_limited`,
but a client without a watch can still browse. It can also command, unless an
[unknown outcome](#unknown-outcomes) blocks it: then only a user's `stop` is allowed.
This keeps silent clients from holding
the last place: without a watch, a connection closes after 60 seconds without application
traffic. If all nine places are taken, an upgrade gets `429`. A place is then free again
after about a minute, or later if every client without a watch keeps sending. Pairing
needs no such place. A client that is already connected can always send `stop`.

When the watch of a client ends, the engine keeps its seat among the eight for 5 seconds.
So a client that is still connected can register again at once, as after an unknown
outcome. After a lost connection, the 5 seconds start when the engine notices the loss,
which can be long before or after the client does. So any attempt to reconnect, even the
first, can find the seat taken. A client that finds no seat gets `rate_limited` and
follows the [delays](#reconnection). A [block](#unknown-outcomes) after an unknown outcome
cannot end before the client has a watch again.

A client can vanish without closing, for example by losing power. An idle watch sends
nothing, so neither side would notice, and the controller would stay locked out.
Therefore both peers turn on **TCP keepalive** on a connection that negotiated this
extension: first probe after 15 seconds without traffic, then every 5 seconds, and
failure after three unanswered probes. The kernel does this. It is no application
heartbeat or WebSocket ping: it wakes neither application, does not count as
application traffic, and says nothing about authority or the player.

Keepalive does not cover data that was sent but never acknowledged. Where the platform
offers a [TCP user timeout](https://www.rfc-editor.org/rfc/rfc5482), both peers also
set it to 30 seconds.

- A vanished client with an idle watch is noticed after about 30 seconds.
- If the engine sent it something first and has no user timeout, the acknowledgement
  limit and then the existing 60 second idle limit release the slot. That is about
  100 seconds after the client vanished at worst.
- A client that restarted gets in sooner if its host answers a probe with a reset.
- The client notices a vanished engine in the same way. Without a user timeout, an
  unacknowledged `watchAck` can delay this until the system gives up, often minutes.

A peer that cannot set these times must not negotiate the extension.

## Reconnection

A client may reconnect by itself only to restore **a player watch that was live with
this same pairing and is still wanted**, until it is live again or a rule below stops
it. This includes a client that was itself restarted. A first connection that never
had a live watch is not retried.

- Wait 2 seconds before the first attempt, then 4, 8, 16, 32 and from then on 60. Add
  a random 0 to 50% to each delay. If the engine gave `Retry-After` or `retryAfterMs`,
  wait at least that long; add the random part to whichever is longer.
- There is one sequence of delays, for upgrades and for watch registrations alike. An
  upgrade with the registration that follows it is one attempt. After a failed
  registration, the next one may use the same connection if it is still open. The
  engine closes a connection without a watch after 60 seconds, which can be shorter
  than the delay. That close is expected: it is no failed attempt, and neither resets
  nor shortens the delay. A client should close the connection itself if the delay is
  60 seconds or more.
- Make one attempt at a time. Return to 2 seconds only after a watch has been live for
  60 seconds. The number of attempts has no limit, but their rate does.
- A round under the [v1 contract](../v1/README.md#following-a-new-address) counts as one
  attempt here. One with a new address may begin during a delay and does not change the
  sequence. In such a client, a `Retry-After` or `retryAfterMs` holds only for the
  address that gave it, and for ten minutes at most.
- Use only the same pin and credential, at the trusted or followed origin of the v1
  contract, or at an announced address as that contract allows. Never fall back to cloud
  or HTTP.
- After each successful upgrade, check the hello, register one watch, and replace all
  old state with its snapshot. Never replay a command, event, acknowledgement or cursor.
- **Stop**, and wait for the user or trusted local administration, on: `401`, but see
  [below](#after-a-401); a wrong
  certificate, origin or pin; an upgrade reply or hello that breaks the base protocol;
  a missing echo; `not_found`; or when the user disables the player. Exception: a client
  that may follow a new address does not stop because of a wrong certificate or pin. It
  has sent nothing, and goes on under the delays above, or less often. It tells the owner
  that another device answers at this address, or that this Cassist has a new key and
  must be paired again. What an answer at a followed or announced address means, and at
  the trusted origin while there is a followed one, is said in the v1 contract.

**A new engine instance is no reason to stop.** An engine gets a new `engineInstance`
whenever it restarts, [even if the bearer survives](../v1/README.md#atomic-ordering-and-bounded-retries).
If the certificate, origin and pin verify, the engine accepts the
bearer, and only the instance in the hello differs, it is the same paired engine after
a restart. The client then:

1. discards every identifier, cursor, track instance, watch and snapshot;
2. treats commands without a reply as unknown, and does not send them again;
3. adopts the new instance for this pairing; and
4. registers a watch as usual.

Here, the origin can also be the address being tried or followed under the v1 rule for a
new address.

An engine that keeps its pairings across restarts must answer `503` with `Retry-After`,
and **never `401`**, while it is still loading them or cannot read them. It cannot know
then that a bearer is wrong, and `401` would tell every owner that the pairing has ended. A client
that gets `503` keeps its credential and follows the delays above.

The pin and the bearer prove the engine, not the instance. If either fails, the client
adopts nothing, and stops unless the exception above applies.

#### After a 401

A `401` can be untrue for a while: if the clock of the computer Cassist runs on is far
ahead for a night, the pairings end. **From the version with the clock repair on, they come
back once the clock is right again. An engine before that soon saves that they ended, and
then they stay ended:** a try after such a `401` cannot succeed any more, and the device
has to be paired again. In both cases a client keeps the credential, says that access has ended, and may try the same one again:

- **By itself** one hour after the last try, plus a random 0 to 50%, and only for 14 days
  after the first of these answers. A longer `Retry-After` counts more. The client stores
  the time of that first answer with the pairing, so that a restart does not begin the 14
  days anew.
- **The clock of the client can be the wrong one,** for example on the same computer. If
  the stored time lies in the future, the client stores the present time in its place. A
  clock that jumps ahead only at the client ends the 14 days too early; then the next point
  still helps.
- **When a person opens the app or asks for it, and when the client starts,** also after the
  14 days, but at most once a minute. The client stores the time of its last try too, so
  that one that starts again and again does not try each time.
- Only for a pairing that has had a live player watch, and never while a person is
  entering a new code. An app on a phone tries only while it is in use, and never wakes up
  for this.
- Each try makes the whole check of the certificate first, and sends nothing to an address
  with another key.
- A try is one round of the [v1 contract](../v1/README.md#following-a-new-address) in a
  client that may follow a new address: the known addresses, then at most one new one.
- What the client says stays until a try works, which means a live player watch, and then
  goes. Any other answer changes neither the text nor the 14 days.
- A try that works, a new pairing, or removing this one ends the tries and deletes the
  stored time.

A device that was really removed stays refused. These tries cost one round an hour, which
is up to three connections in a client that may follow a new address.

A connection that never had a player watch gives no permission to reconnect.
Reconnecting to refresh a position, or to keep a connection busy, is polling and
remains forbidden.

### Exceptions in older documents

These documents forbid what this contract allows. Each keeps its rule and names one
exception for this extension:

| Document | Exception |
| --- | --- |
| [LAN service](../../engine/lan-service.md#native-app-wss) | Reconnecting in the background. Also kernel TCP keepalive, on every connection that negotiated the header |
| [App wire](README.md#authenticated-binding-before-hello), direct proof | Adopting the instance of a restarted engine |
| [App wire](README.md#authenticated-binding-before-hello), temporary refusal | Retrying, also by the Home Assistant client |
| [App wire](README.md#bounds-and-lifecycle), `cancel` | Using the reply to a cancelled command |
| [v1 API](../v1/README.md#bootstrap-and-authority), `engineInstance` | Adopting the instance of a restarted engine |
| [Android routing](../../android/routing.md) | Trying again [after a 401](#after-a-401) by a timer |
| [App transport](../../docs/ws-routing.md#select-exactly-one-route-per-app-and-engine) | An independent automation counts as a new decision |

The exceptions apply only to a client and an engine that negotiated
`Cassist-Local-Player: 1`. Every other client and extension keeps the rule itself. An
engine may echo it only with
[everything the contract asks for](#what-an-engine-needs-before-it-may-echo).

The [v1 API](../v1/README.md#bootstrap-and-authority) also lets any client save a mark
before it sends a pairing grant. The mark holds no grant, nonce or token and only leads
to a text for the owner. It never permits a second send, and it has nothing to do with
reconnecting.

## Versions

- All objects are closed in both directions. An unknown field, state, error name or
  reason makes a message [malformed](#malformed-messages).
- So any new field, value or command needs a new version. A later version uses a header
  name of its own. A client can then offer both on one upgrade, and the engine echoes
  the one it chose.
- The reason: a client and an engine are often updated at different times. A new field
  without negotiation breaks every partner that does not know it yet. A client closes
  the connection. An engine answers a request with `invalid_request`, so that this
  function fails, and closes the connection after such a `watchAck` or `watchClose`.
- A missing echo or a refused message does not say which side is older.
- An engine that gains a new player error name maps it to a listed one until then.

| Client | Engine | Result |
| --- | --- | --- |
| Offers | Does not know the header, or does not negotiate it yet | No echo. The base protocol works; the client shows the player as unsupported |
| Does not offer | Supports it | Nothing changes. A `localplayer.*` request gets `capability_unsupported` |
| Does not offer | Does not know the operation | `unsupported_operation` |
| Offers | Supports it, no player or no right | Echo, then `not_found` |

## What an engine needs before it may echo

An engine may echo the header only if it has all of these, complete and working
together:

- **A connection to the player**, with [change signals](#what-the-player-must-signal),
  track instances, folder lists in playing order and
  [commands in order](#how-the-player-must-take-commands). The player must run inside the
  engine process that serves the paired connection. Its private socket
  [must not be proxied](../../docs/local-player.md#decisions) to an app.
- **Identifiers, pages, cursors and limits** for each controller.
- **A way for the operator to give the local-player right.**
- **Four requests in progress** on one connection, the rules for cancelled commands and
  for `stop`, and TCP keepalive.

This is about the software, not about one installation. So an engine that has all of this
but no configured player still echoes the header, and answers `not_found`. A build for a
system on which the player cannot run does not echo it.

### What the player must signal

The engine needs one event that wakes it, and one count that it can read in the same
step as the status. The event must fire when any of these changes:

| Signal | Changes when |
| --- | --- |
| State, track title, queue, skips, error, duration, track instance | Their value changes |
| Jump count: seek | The player accepts a seek. A refused seek does not count |
| Jump count: pause and resume | The state really changes from `playing` to `paused` or back. A repeated pause does not count |
| Jump count: position | Content is rendered, and its position is more than 1 second from the expected one |

The jump count only rises, for as long as the player runs. It may be several counts, if
all of them are read in the same step. It is needed because the state after a pause and
a resume equals the state before.

**The expected position** needs one pair of values: a position and the monotonic time at
which it held. The player sets the pair whenever the jump count rises and whenever a
track instance begins. While playing, the expected position is that position plus the
time since. While paused, nothing is expected or compared; the resume sets the pair
again. The player compares when it renders a block of content, not on a timer and not
while it waits. So a wait wakes nobody until it is over. A track instance that takes
more than 1 second to produce its first content counts once, when it does.

The player may render a little ahead to fill its buffers. That lead must stay below 1
second on a real output. An output that does not play in real time, such as a test
device, can cause an event each second, which is the coalescing limit.

The player's interface inside the engine process signals all four rows.

### How the player must take commands

- **Handover does not wait.** The player takes a command into its queue at once, or
  refuses it at once and never runs it. A refusal is distinct from a late answer. A
  `stop` is never refused because the queue is full.
- **Commands run in the order of handover**, one at a time, `stop` included.
- **The engine can still wait for the end of a command after it has given up on the
  reply.** It needs this to know when it may hand over the next one. Finished means that
  the player's thread has carried the command out and that the status shows it. It does
  not mean that a file opened or that sound came out.
- If the player's thread ends first, the wait ends with an error. The command is then
  unknown. Nothing that was handed over runs any more, and further commands get
  `unavailable`.

The player's interface inside the engine process works like this. Its private socket for
the command line does not tell as much: it waits 4 seconds for the end of a command and
then reports `player_busy`, which it also reports for a full queue.

## Known gaps

These do not block the contract, but clients should know them:

- **An automation cannot start a chosen folder yet.** Identifiers cannot be stored, and
  version 1 has no lasting reference to a folder or favourite. A user has to browse.
- There is no artwork, and lists have only the names of files. The [volume](player-volume.md), and the
  [title, artist and album](player-tags.md) of what plays, are additions that a client negotiates, and so are
  [repeat and shuffle](player-modes.md).
- `durationMs` stays null for files that state no length, such as raw AAC.
- A wait for storage or decoding is not shown while it lasts, and neither are names left
  out of a listing.
- An engine forgets all pairings when it restarts, unless it was started with a store
  for them. The player's own process uses such a store if its owner turns network
  control on. Without one, a client gets `401` after a restart, and must be paired
  again: the tries [after a 401](#after-a-401) cannot help there. Stored pairings must follow the `503` rule [above](#reconnection), and keep the
  local-player right too: a restored pairing without it gets `not_found`, which also
  stops the client. Only then does reconnection survive an engine restart.

## Verification

The [app-wire tests](tests/check) check the schema, every example, message sizes, the
rules that the schema cannot express, and the whole table of error names, also against
the player's source. They run no engine, socket, player or storage. An implementation must
separately prove handover, revocation races, hung storage, vanished clients and
reconnection with real connections.
