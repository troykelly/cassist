# Optional direct local player · v1 binding

This extends the [app WebSocket protocol](README.md) so that a paired client, such
as Home Assistant, can browse, watch and control the engine's private
[local player](../../docs/local-player.md). It is a contract with offline tests.
No engine or client implements it yet; see
[what the player lacks](#what-the-player-cannot-provide-today).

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
- An engine that echoes the header announces `maxInFlight` of at least 2, so that a
  slow browse cannot block `stop`.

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
player watch is allowed per connection. It also counts towards the existing limits of
four watches per controller and 64 per engine. Excess gets `rate_limited`.

| Field | Meaning |
| --- | --- |
| `state` | `stopped`, `playing`, `paused` or `failed` |
| `controlAllowed` | `true` only if this controller may command. A hint, not authority |
| `track` | Null when there is none. Otherwise the five fields below |
| `track.trackInstance` | Which playback this is: see [Track instance](#track-instance) |
| `track.title` | File name without its folder or extension |
| `track.positionMs` | Position rendered when sampled. It stays at 7 days if a track is longer |
| `track.sampleAgeMs` | Age of that sample when the message was serialized, on the engine's monotonic clock |
| `track.durationMs` | Duration, or null if unknown or longer than 7 days |
| `queue` | Null for a single file. Otherwise `position` from 1, `length`, and `truncated` if the folder holds more files than the queue |
| `skipped` | Null if nothing was skipped. Otherwise `count`, and the `lastTitle` tried with its `lastError` |
| `error` | An [error name](#player-error-names) when `state` is `failed`, otherwise null |

All fields are always present. `queue` and `skipped` have the meaning and lifetime
that [player status](../../docs/local-player.md#use) gives them. So `skipped` can
remain after a folder ends.

**What causes an event.** A change of any field except `positionMs` and
`sampleAgeMs` does. So does a `seek` that the player took, from any client, because
other clients cannot know of the jump. The passing of time never does: position alone
causes no event. When comparing snapshots, leave out those two fields but count a
seek since the last one as a change.

**Showing progress.** While `state` is `playing`, a client may estimate the position
as `positionMs + sampleAgeMs` plus the time since it received the message, on its own
monotonic clock and no further than a known duration. In any other state the position
stands still. This is only an estimate. Silence while the player waits for a file or
for decoding, including up to 5 minutes after a far seek in an MP3 file, is not
reported. The next snapshot corrects it. Never poll or register again to refresh it.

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

The player compares `trackInstance` in the same step that performs the seek. A
comparison made earlier could be out of date. A mismatch is rejected with
`stale_track` and changes nothing.

### Outcomes

| Result | Meaning |
| --- | --- |
| `{outcome: "accepted"}` | The player took the command. A file may still fail to open or decode, and nothing is claimed about sound |
| `{outcome: "rejected", reason}` | The command had no effect |
| `{outcome: "unknown"}` | It may have taken effect, or may still do so |
| Base `error` | The command never reached the player, so it had no effect |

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
| `library_busy` | Too many calls are waiting for storage |
| `library_io` | Storage failed |
| `unsupported_kernel` | The engine's host lacks a needed kernel feature |

**Handover** is the moment when the engine gives the command to the player. Right
before it the engine checks, as one step with revocation, that the connection,
bearer, right and permission are current, that the request was not cancelled, and
that at least 500 ms of its deadline are left. A command with a shorter `timeoutMs`
therefore always gets `deadline_exceeded`. After handover nothing can be undone:

- Before handover, a failure is an `error` or a rejection. A `play` that is given up
  while waiting for storage gets `deadline_exceeded` or `cancelled` and is dropped. It
  never plays late. If the engine cannot tell whether handover happened, it sends
  `unknown`.
- After handover, the engine sends `accepted`, `rejected` or `unknown`, and never an
  `error`. If the player has not answered 250 ms before the deadline, the engine sends
  `unknown`. `cancel` is ignored.

The client also treats a lost, late or malformed reply, and a lost connection, as
unknown. **An unknown command is never sent again**, by client or engine, on this or
another connection. The client reads the status instead: it closes its watch if it
has one and registers a new one, once, for a fresh snapshot. That snapshot shows the
present state. It does not prove what became of the command, which may still take
effect and then causes an event. A new command needs a new cause, such as a user
action or a newly triggered automation, and that fresh snapshot.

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

A title is one name: a folder's name, or a file's without its extension. It is
untrusted text to display, not markup, and need not be unique. The player already
leaves out names that are not UTF-8, or that contain control or text-direction
characters. No message or error contains a path, and a client must not build one from
titles.

### Identifiers

An identifier is 128 random bits in unpadded base64url. It stands for a name in the
library, not for the contents of a file. It carries no meaning and grants nothing.

- It belongs to one controller and one run of the player. It survives a reconnect
  within that run. For anyone else, and after a restart, it is unknown. Clients must
  not store it, for example in an automation.
- The engine keeps at most 4,096 per controller. When full, it forgets the one that
  this controller has not received or used for longest. An entry keeps its identifier
  until it is forgotten. All of them go when the controller is revoked or expires.
- Identifiers are kept for at most four controllers. To make room, the engine forgets
  those of a controller without a connection, longest unused first.
- The stored names take at most 2 MiB per controller. The engine stores a folder's path
  once, not with each item, and forgets identifiers sooner if this limit is reached.
- An unknown or forgotten identifier gets `not_found`, exactly like a missing file. So
  does one whose file has become a folder, or the reverse. The client can browse again
  from the root. It must not guess another item to play.

### Pages

The engine reads a folder once, for the first page, and holds that list for the later
pages. So pages never mix two states of a folder, and items are neither repeated nor
lost between them. If the folder changes meanwhile, the pages do not show it: a new
file is missing, and playing a removed one gets `not_found`. To see the change, browse
again without a cursor.

Each connection has one held list, of at most 320 KiB. It counts towards the base
payload budget of the connection. It ends 5 minutes after its first page, when the
connection ends, or when a browse without a cursor succeeds. Its cursors then get
`cursor_expired`, and so does a cursor that is unknown or names another folder. The
client drops the pages it has and may start again when the user asks. A cursor can be
used again while it is valid and gives the same page.

Browse uses only the codes `invalid_request`, `capability_unsupported`, `not_found`, `cursor_expired`, `rate_limited`, `unavailable`, `deadline_exceeded` and `cancelled`.

## Slow or hung storage

A blocked filesystem call cannot be cancelled. When a request ends first, the engine
abandons the call, drops its late answer, and keeps counting it until it returns.

- A controller has at most one browse and one `play` waiting for storage, including
  abandoned ones, across reconnects. Another gets `rate_limited`. The player's own
  limit of four storage calls also applies.
- Storage is never read while the engine holds an authority lock or on the render
  path, nor to answer a watch, a cursor or any command other than `play`.
- So `pause`, `resume`, `next`, `previous`, `stop` and `seek` still reach the player.
  To stop music while a `play` is still waiting, the client cancels that `play`, waits
  for its reply, and then sends `stop`.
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
| Requests in progress per connection | One browse and one command; excess gets `rate_limited` |
| Commands handed over and unanswered per controller | One, across reconnects; excess gets `rate_limited` |
| Identifiers | 4,096 per controller, for four controllers |
| Names stored with identifiers | 2 MiB per controller |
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
| `player_busy`, `timed_out` | **unknown** | `unavailable` | never |
| `player_unavailable`, `server_io` | **unknown** | `unavailable` | never |
| `shutting_down` | error `unavailable` | `unavailable` | never |
| `not_active` | rejected `not_active` | never | never |
| `invalid_position` | rejected `invalid_position` | never | never |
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
| `internal` | **unknown** | `unavailable` | same name |
| `list_truncated` | never | no error; sets `truncated` | never |
| `malformed_request`, `request_too_large`, `request_timed_out` | never | never | never |
| `invalid_arguments`, `invalid_response`, `client_io`, `busy`, `not_running`, `wrong_user` | never | never | never |
| `already_running`, `library_unavailable`, `unsupported_device`, `shutdown_incomplete` | never | never | never |
| `runtime_directory_missing`, `runtime_directory_refused`, `socket_refused`, `socket_unavailable`, `user_unavailable` | never | never | never |

`player_busy` stays unknown even though it can also mean that the player's queue was
full, because the name does not tell the two apart. `player_unavailable` and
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
credential would then disconnect each other forever.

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
- Make one attempt at a time. Return to 2 seconds only after a watch has been live for
  60 seconds. The number of attempts has no limit, but their rate does.
- Use only the same pinned origin and credential. Never fall back to cloud or HTTP.
- After each successful upgrade, check the hello, register one watch, and replace all
  old state with its snapshot. Never replay a command, event, acknowledgement or cursor.
- **Stop**, and wait for the user or trusted local administration, on: `401`; a
  certificate, pin, protocol or engine instance mismatch; a missing echo;
  `not_found`; or when the user disables the player.

The same delays apply between watch registrations on a connection that is still open.
A connection that never had a player watch gives no permission to reconnect. Reconnecting to
refresh a position, or to keep a connection busy, is polling and remains forbidden.

### Existing wording to change

These sentences are quoted from the current documents, which this change leaves alone.
The first two conflict with the rules above. The third does not, but needs a limit.
Until they are changed, they win and no client may reconnect by itself under this
extension.

> [engine/lan-service.md, about line 167](../../engine/lan-service.md#native-app-wss)
> This is not a reconnect trigger: clients must not add background reconnects, polling, or keepalive workarounds.

Proposed: "This is not a reconnect trigger. Clients must not add polling or
application keepalives. A client may reconnect in the background only under the local
player reconnection rules, and that extension also uses kernel TCP keepalive." Link
"local player reconnection rules" to the section above.

> [README.md, about line 10](README.md#authenticated-binding-before-hello)
> The Home Assistant client never retries; any other client's reconnect policy must be bounded and honour `Retry-After`.

Proposed: "Any client's reconnect policy must be bounded and honour `Retry-After`. The
Home Assistant client retries only under the
[local player reconnection rules](local-player.md#reconnection), and never otherwise."

> [README.md, about line 8](README.md#authenticated-binding-before-hello)
> On a mismatch with a previously verified known instance, close and reacquire trusted state, not a cloud fallback.

Proposed: append "Automatic reconnection stops at such a mismatch."

## Versions

- All objects are closed in both directions. A client that receives an unknown field,
  state, error name or reason treats the message as malformed. It then closes the watch
  or, for a command, treats the outcome as unknown.
- So any new field, value or command needs a new version. A later version uses a header
  name of its own. A client can then offer both on one upgrade, and the engine echoes
  the one it chose.
- An engine that gains a new player error name maps it to a listed one until then.

| Client | Engine | Result |
| --- | --- | --- |
| Offers | Does not know the header | No echo. The base protocol works; the client shows the player as unsupported |
| Does not offer | Supports it | Nothing changes. A `localplayer.*` request gets `capability_unsupported` |
| Does not offer | Does not know the operation | `unsupported_operation` |
| Offers | Supports it, no player or no right | Echo, then `not_found` |

## What the player cannot provide today

The contract asks for these. They must exist before an engine may echo the header:

- **A place to run.** The player is its own process with a private socket that
  [must not be proxied](../../docs/local-player.md#decisions) to an app. It must run
  inside the engine process that serves the paired connection.
- **Change notification.** Player status can only be asked for. Watching needs an
  event from the player, not a timer that reads its status.
- **Track instance**, and a seek that compares it in the player's own thread.
- **Identifiers, pages and held lists.** `list` takes paths, returns all entries at
  once, and sorts by bytes rather than in playing order.
- **The local-player right**, its grant, and a choice for the operator to give it.
- **At least two requests in progress** on one connection. The
  [LAN service](../../engine/lan-service.md#native-app-wss) allows one today. Also a
  `cancel` that is ignored after handover, and TCP keepalive.

These gaps do not block the contract, but clients should know them:

- `durationMs` is always null for now: the player does not learn durations.
- Buffering, and names that were left out of a listing, are not reported.
- The engine forgets all pairings when it restarts. A client then gets `401` and must
  be paired again, so reconnection cannot survive an engine restart.
- An engine accepts two app connections in total. A client that watches all day keeps
  one of them.

## Verification

The [app-wire tests](tests/check) check the schema, every example, message sizes, the
rules that the schema cannot express, and that the table of error names matches the
player's source. They run no engine, socket, player or storage. An implementation must
separately prove handover, revocation races, hung storage, vanished clients and
reconnection with real connections.
