# Router API · v1

Cassist is a router: inputs, buses, routes and outputs. This is the one API for the apps, Home
Assistant, the web interface, AI agents and other programs. **This is a contract, not a claim
of production support.** The [local fake engine](../../tools/fake-engine/README.md) exercises
parts of the contract for client development. It plays no audio and controls no real devices.

[operations.json](operations.json) has every operation with its schemas, rights, descriptions and
errors. The messages over WebSocket, the HTTP paths and the tools for AI agents are to be made from
it. [examples.json](examples.json) has good and wrong messages for all of them. The router replaces
the single player: no client supports both. What still comes from the older texts is named in
section 11.

## 1. The model

- An **input** gives sound: *established* (AES67, VBAN, WebRTC ...) or *created* (a **player** for
  files and books, a URL, an announcement).
- **Everything that sounds is a bus.** Every input is one, with the same `id`; the list `buses` has
  only created ones. A **created bus** has no sound of its own: what is routed into it is mixed, and
  it is routed on like an input.
- An **output** takes sound.
- A **route** goes `from` an input or a bus `to` an output or a bus, with its own gain and mute. It
  is the only kind of connection, so mixing needs nothing more.
- One bus on several outputs plays in sync. Several routes to one output or bus are mixed. A bus can
  go nowhere, and an output can be silent: both are normal.

- A **group** is a lasting name for several outputs, such as "Downstairs". It has no sound and no
  route of its own: what is done to it is done to its outputs, in one step.

A simple client needs only inputs, outputs and routes. It never has to show a bus that nobody made.

| List | Fields |
| --- | --- |
| `inputs` | `id`, `name`, `kind`, `media`, `channels`, `created`, `createdBy`, `removable`, `temporary`, `state`, `reason`, `forMs`, `waitsFor`, `startsInMs`, `can`, `whenUnheard`, `pausedByStop`, `lead`, `health`, `duck`, `player`, `revision` |
| `buses` | `id`, `name`, `media`, `channels`, `createdBy`, `state`, `reason`, `revision` |
| `outputs` | `id`, `name`, `kind`, `media`, `channels`, `available`, `connection`, `reason`, `listeners`, `members`, `volume`, `volumeUnread`, `can`, `delayMs`, `sync`, `syncInSeconds`, `exactSync`, `stillHeard`, `correctionMs`, `correctionRange`, `health`, `revision` |
| `groups` | `id`, `name`, `outputs: [ids]`, `together`, `volume`, `createdBy`, `revision` |
| `routes` | `id`, `from`, `to`, `media`, `gain`, `mute`, `fade`, `state`, `reason`, `temporary` |

- `media` is `["audio"]` for now, so that video needs no new form later.
- Input `state`: `stopped`, `playing`, `paused`, `failed` for a player, a `url` and an
  `announcement`, which all have a filled `player`; `playing`, `waiting`, `failed` for the others,
  the *live inputs*; and for all `starting` (section 3). **A `state` that a client does not know
  means "not heard, and not known":** it never shows it as stopped or as well. A `url` has the
  commands of a player. **An `announcement` has only `play` and `stop`;** everything else is
  `unsupported`. `reason` and `forMs` say why and for how long.
- `player`: null, or `track`, `queue`, `modes`, `tags`, `preparing`, `skipped` as section 11 says,
  and `sleep` (section 3). A book can be copied while something else still plays.
- `can`: what works now, so that nobody has to guess.
- **`available` says only whether the device is there and switched on.** One that another app uses
  is there: `available` stays true, with the reason `other_app`. A client shows it as "in use" and
  offers no start there, because `playHere` would be `output_in_use`.
- `connection` can be `sending`, if nobody can know whether somebody listens. `listeners` is a
  number or null.
- `members`, for a group that somebody made elsewhere, such as a Google speaker group: null (it is
  no such group), `"unknown"`, or a list of output ids. If the list is known, a `route` that would
  play a device twice is refused with `group_member`. If it is unknown, it is accepted, and the
  answer has the warning `members_unknown`: "This speaker group may contain a speaker that already
  plays this."
- An input of the kind `cast` (somebody casts to Cassist) is `playing` or `waiting`, exists without
  a route, and its sender controls it.
- `gain`: whole tenths of a decibel, from -900 to 120 (-90.0 to +12.0 dB). Silence is `mute`, not a
  gain. `fade`: null, or `{to, leftMs, curve}` while one runs.
- **`channels`:** 1 to 8, or null while it is not known. For every route: one channel into more goes
  to the first two; fewer into more go channel by channel, and the rest is silent; **more into fewer
  is refused** with `format_unsupported`, so that nothing is ever mixed down by accident.
- **Ids** have one form, `[A-Za-z0-9_-]{1,64}`, are opaque, and are kept over a restart, except
  those of temporary inputs and of what was made with `saved: "not_on_disk"` (section 3). None is
  ever given twice.
- **No fixed number** of anything, except 200 outputs in a group; `no_capacity` says when the
  computer cannot do more, and nothing that runs is ended for it. For now, a sound has at most 8
  channels; more is refused, not cut.
- **`health`** of an input or output: `{state, forMs, message}`. `state` is `ok` or an open word
  such as `gaps`, `clock_unsteady`, `unreachable`, or `engine_late` if the computer itself does not
  have the sound ready in time, which goes before `gaps`, so that nobody blames the Wi-Fi; `message`
  is a fixed sentence for that word, such as "This speaker loses sound again and again. Check its
  Wi-Fi.", never with a name or address. `reason` says why something does not play; `health` says
  what is wrong although it may play. **`unknown`, if a kind can measure nothing, such as plain
  multicast; a client never shows that as good.** An output that nobody uses is `unknown` too,
  unless it was measured. More on request: `details` in section 3.
- **A route sounds only if its `state` is `playing` and `mute` is false.** With any other `state`,
  also one that a client does not know, it is shown as silent, whatever its `reason` says or does
  not say. `mute` changes no `state`: a muted route of something that plays is `playing` with `mute:
  true`, and is shown as muted. A bus into which nothing sounds is `stopped`, and a route from it is
  `waiting`, both without a `reason` of their own: the client finds the reason at the routes into
  that bus.
- **Open words,** with those known today under `words` in operations.json (`[a-z][a-z0-9_]{0,63}`)
  in `kind`, `state`, `connection`, `reason`, `sync`, `can`, `code` and the `error` of `preparing`.
  A client shows a general text for one that it does not know.
- **Names from outside are untrusted. The engine cleans them:** no control or direction characters,
  at most 255 bytes, cut at a whole character; an empty or invisible one becomes its kind and a
  number. If two devices claim the same id, the engine keeps the first. So one bad device cannot cut
  off every client. **In a request,** a name of only spaces or invisible characters is refused.

## 2. Changing it: `apply`

A list of changes: **the engine accepts all of them or none.** Accepted is not heard: a new input
can still fail later, with a reason in the lists.

**The changes are worked through in order. Each one sees the result of those before it,** and only
the result of the whole list is heard. So `unroute` and then `route` finds the output free, and a
player moved that way plays on: whether anybody hears it is looked at only after the whole list, and
a `route` from something that was removed before it is `not_found`. If the same thing is set twice,
the last one counts. **Commands are not settings: each one runs,** so two `next` without
`trackInstance` skip two tracks, at most 4 for each input in a list. Nothing of a list takes effect
before all of it can: if a `play` in it is dropped by a `stop`, the whole list is dropped with
`cancelled`. `expect` is compared with the state before the list.

| Change | Fields |
| --- | --- |
| `createInput` | `inputKind` (`player`, `url`, `announcement`), `name`, `source`, `temporary`, `whenUnheard`, `duck`, `ref`. It does not start: add a `transport` to the list |
| `createBus` | `name`, `channels` (1 to 8, default 2, fixed for the life of the bus), `ref` |
| `remove` | A created input or bus: its routes end. A group: only the name goes, and its outputs play on |
| `route` | `from`, `to`, `gain`, `mute`, `ifBusy`, `ifLate` (section 4). What is left out stays as it is, or begins with 0 and not muted |
| `setRoute`, `unroute` | `route` (its id), or `from` and `to`: there is at most one for each pair |
| `setRoutes` | `to`, `from: [ids]`, `ifLate`: exactly these. A route that stays keeps its gain and mute. **Routes of temporary inputs stay** |
| `playHere` | `output`, `source`, `ifBusy`, `ifLate`, `ref`. **Without `source`** it finds or makes the player and routes it, but starts nothing; `changed: false` if it is there already |
| `fade` | A route, `gain` (or `mute: true` at the end), `ms`, `curve` |
| `crossfade` | `to` (output or bus), `out` and `in` (each an input or bus), `ms`, `curve`, `ifLate` |
| `createGroup` | `name`, `outputs`, `ref` |
| `setGroup` | `group`, `name`, `outputs`: exactly these; or `add`, `take` for some; `ifBusy`, `ifLate` |
| `enqueue` | `input` or `output`, `source` (only an `id`), `at`: `end`, `next` or `now`, `ifBusy` (only with `output`) |
| `moveQueued` | `input`, `item`, `after`: an item, or null for "it comes next" |
| `dequeue` | `input`, and `items`, or `all: true` with `revision` |
| `transport`, `setVolume` | As in section 3 |
| `rename`, `setInput` | `name`; `whenUnheard`, `leadMs` |

- **`ref`:** a short name that the caller chooses, `"ref": "a"`. Later in the same list, `"ref:a"`
  stands wherever that input, bus or group is named. No id has a colon, so it cannot be mistaken.
  The same `ref` twice is refused.
- **`ifBusy`:** `refuse`, `mix` or `replace`, if an **output** has another route already. A bus is
  made for mixing, so it is never busy. **Left out, it is `refuse`** (`output_busy`), so nobody is
  interrupted by accident. Temporary inputs do not make an output busy. To remove an input or bus
  that plays somewhere needs `replace` too (`in_use`).
  - It counts for a **new** route. If the route exists already, also one that is silent after a
    crash, it is never `output_busy`, and `refuse` and `mix` change nothing for the others.
  - `replace` ends all other routes to this output, except those of temporary inputs. It never
    ends the inputs or buses themselves, and nothing in other rooms.
  - If the members of a Google speaker group are known, it counts in both directions: the group is
    busy if something plays on one of them, and each of them is busy if something plays on the
    group. `mix` between the group and one of its members is refused with `group_member`, because
    such a speaker cannot mix. Two sounds that both go to the same output, also to the group, are
    mixed by the engine as everywhere.
- **`playHere` is made by the engine,** so that no two clients make a player for the same room:
  1. If a player goes to this output, and no other input or bus that is not temporary does, that one
     plays, on all its outputs. So joined rooms stay together.
  2. Otherwise the player that the engine made for this output before, if it goes nowhere and is
     `stopped` or `failed`: it is routed again, with its repeat and shuffle. **A paused one is left
     alone,** so a place in a book is not lost without a question. If there are several, the one
     used last.
  3. Otherwise a new one, named after the output ("Kitchen player"). If that name exists already, it
     gets a number ("Kitchen player 2").

  "A player" is an input of the kind `player`, not a `url`. **A paused player that goes nowhere and
  that the engine made by itself, with `playHere`, is removed 7 days after its last use,** or
  earlier if memory is needed, the one used longest ago first. One that somebody created with
  `createInput` or renamed is never removed by itself.

  | What is there | `refuse` (default) | `mix` | `replace` |
  | --- | --- | --- | --- |
  | Nothing | the player of rule 2 or 3 plays | the same | the same |
  | The player of rule 1, idle | it plays | it plays | it plays |
  | The player of rule 1, not idle | `output_busy` | `unsupported`: one player plays one thing | it plays the new source |
  | Something else, without the player that the engine made for this output | `output_busy` | the player of rule 2 or 3 is added | the other routes **here** end, that player plays |
  | Something else, and that player too | `output_busy` | it plays if it is idle, otherwise `unsupported` | the other routes here end, it plays |

  *Idle* is a player that is `stopped` or `failed` and has nothing in `preparing` that is `copying`
  or `held`. A copy that is `ready` or `failed` there keeps no room busy.
  - **Without `source`** it only prepares, and `replace` is refused with `invalid_request`. If the
    player is there already: `changed: false`. If nothing is there: it is found or made, and routed;
    here rule 2 also takes a paused one, the one used last, which stays paused. If only something
    else is there: `output_busy`, or with `mix` it is added.
  - The result has the `id` of the player, and `ref` works on it. So two silent rooms are joined
    with `playHere` (kitchen, `ref: "a"`) and `setRoutes` (living room, from `ref:a`) in one list.
- **`playHere` on a group:** the same rules, with "goes to every output of the group" in place of
  "goes to this output". If another input also plays in only some of its rooms, those rooms are
  busy. A player that the engine made for the group before is used again only if it goes nowhere
  outside the group; otherwise there is a new one ("Downstairs player"). In rule 1, a room outside
  the group that shares the player hears the new music too. If one speaker of the group cannot be
  reached, all is refused, and `id` names it.
- **`source`** is what to play: an entry from `browse` (`{"id": ...}`) or a URL (`{"url": ...}`).
  For a book or an episode, `begin: "start"` plays it from the beginning; left out, it goes on where
  it was last heard.
- **The list of a player** (`queue`): what plays now and later, in the order of playing, also with
  shuffle. It begins with what plays now, and the way back is `previous`.
  - Each item has an `item` of its own, also the same track twice. **Places are said by neighbour,
    never by number,** so two people do not get into each other's way. To take out what is gone is
    `changed: false`. To move it, or to put something after what is gone, is `not_found`. Behind an
    item that something prepared already follows, it comes after that. Only `all: true` needs the
    `revision` that the person saw, otherwise `stale`; it leaves what is begun.
  - **What already plays never stumbles.** `begun: true`: the sound of an item is prepared already.
    That is what plays, and some time before its end also the one after it. How long before depends
    on the slowest room and can change, so a client expects no fixed time. To move it or take it out
    is `already_begun`, although the one before it still plays. `at: "next"` and `after: null` mean
    after the last one that is begun. **In a stopped player nothing is begun:** there they mean the
    very first place.
  - **`at: "now"`** plays the new one at once, and the rest of the list stays behind it. This ends a
    book that plays; its place is kept. If the list is empty or has run out, whatever is added
    begins at once. A player that somebody has stopped or paused with a list only takes `end` and
    `next`, and nothing sounds.
  - A folder is added as its files, and a book as one item: shuffle moves it as a whole. What is
    begun stays in front, and everything else follows it in another order, also what was played
    before. Turned off, the list goes on from there in its own order, and `repeat` with `one` does
    nothing to a book. While a book plays, `position` and `length` count its files, and `item` is
    the book.
  - **With `output`:** the player that is routed to all of these outputs, if nothing else is; a list
    of its own never makes it busy. In every other case the rules and the table of `playHere` count,
    with `ifBusy`.
  - `play` with a `source` replaces the list. `stop` keeps it, and `play` then begins with its first
    item: the one that was the last to play, unless something was put before it. What has been
    played is not shown any more; `previous` brings it back, and so does a new round, or `play` once
    the list has run out. After a restart of the engine it is gone, and `queue` is null. At most
    1,024 items from the present one on; if one `enqueue` would be more, nothing of it is added:
    `queue_full`. What was played longest ago is forgotten if the room is needed.
  - In `state`, `queue` has `item` and `revision`. **`revision` changes when the list or its order
    does,** also by shuffle, on the way back, with a new round and when it has run out. It does not
    change when the next title begins: a client then takes off what stands before `item`. Only a
    client that shows the list reads it again.
- **Groups:** `route`, `unroute`, `setRoute`, `setRoutes`, `playHere`, `fade`, `crossfade` and
  `setVolume` take a group wherever they take an output. The engine turns that into ordinary routes
  to each of its outputs, **all of them or none.**
  - `setRoute`, `unroute` and `fade` act on the routes that are there; if there is none at all,
    `setRoute` and `fade` get `not_found`. A `crossfade` needs `out` in every room.
  - `ifBusy` counts for every output of the group: if one is busy, `refuse` refuses all, and `id`
    names it, and `current` has the routes to it. If `id` is a group, `current.routes` is empty.
  - **An output that is added** gets the routes that all others in the group share; `ifBusy` and
    `ifLate` count for it. **One that is taken out** loses exactly those, also if they came through
    another group; it is silent if nothing else goes there. The others go on without a gap. The last
    output cannot be taken out (`invalid_request`); remove the group instead. The same id in `add`
    and `take` is refused too.
  - `together`: whether all its outputs have the same routes now. If somebody plays something else
    in one room, the group stays, with `together: false`; the next `playHere` or `setRoutes` on the
    group brings it back.
  - An output can be in several groups ("Downstairs", "Whole house"). A Google speaker group is one
    output; if it is known that a device in it is in the same group here, that is refused with
    `overlap`.
- **`fade` and `crossfade` run in the engine** and go on if the client leaves. At the end of a
  crossfade, the route of `out` is gone. A new fade on the same thing begins at the gain of that
  moment, so there is no jump. A `setRoute` during a fade ends it, and so does the end of the route;
  only with `onlyDown` it can go on (section 3). **That is also how to stop a fade:** `setRoute`
  with `mute: false` and without `gain` holds the gain of that moment. In a crossfade it stops both
  sides, each at its gain of that moment, and the old route stays. A client sends it with `expect`:
  the end of a fade changes the `revision`, so a stop that comes too late gets `stale`, and does not
  make a sound that has faded to silence loud again. After `stale` the client shows what is so now,
  and the person can tap again. For a group, `expect` names its outputs.
  - **If one side of a crossfade ends in another way,** because it is taken off or gets a `gain` of
    its own, the other goes on alone: `in` to its target, `out` back to its gain from before.
    **`out` does not rise if `in` got a `gain` with `onlyDown`:** it goes on to its end. Nor if any
    other command that ended `in` was late (section 3 says what late is): then it stays at its gain
    of that moment.
  - A `fade` with `gain` on a muted route begins in silence and ends the mute.
  - Meanwhile, `gain` is that of the moment when the message was made. Curves: `linear` (left out:
    for `fade`) and `equal_power` (for `crossfade`). **A crossfade never fades into silence:**
    without `ifLate`, or with `adjust`, the old sound goes on, and the fade begins when the new one
    is in sync. If that never happens, because an address fails or a sender is missing, the old
    sound stays, and the route of `in` shows the reason. A client shows that, and does not wait for
    an end. The one exception is a drive that is lost during the fade (section 5). What else plays
    there stays, so a crossfade is never `output_busy`. A `fade` with `gain` and `mute: true` ends
    silent, and that gain counts when it is heard again. A player that comes in starts only if the
    list says so (`transport`).
- **Every change of gain, mute or route is a short ramp,** also without `fade`. No client has to
  avoid a click.
- **Several clients:** `expect: {ID: REVISION}` for the inputs, outputs, buses and groups that a
  client has looked at. If somebody changed one, all is refused with `stale`. **A `revision`
  changes** when a route to it begins or ends, or its gain or mute changes; that of a group, when
  its name or outputs change; that of an input, when the rooms that it reaches change, also through
  buses, when a command changes its `state`, or when it gets another source. Volume, name of an
  output, health, position, the next title, `next`, `previous` and the end of the list do not count.
  **While a fade runs, the moving `gain` is no news and changes no `revision`; its begin and its end
  are and do.** An id of anything else is `invalid_request`. A change in the kitchen does not refuse
  one in the bedroom. **Whatever makes sound start, move or get louder carries what the person
  saw:** the input, and the rooms and buses that he was shown. So new music on a player does not
  reach a room that somebody added meanwhile. **A plain `stop`, turning down and muting never carry
  `expect`:** silence is not refused. A Stop after a question that named the rooms carries it, and
  after `stale` the client asks anew, with the rooms of now. It never sends a tap again by itself.
  `transport` alone has no `expect`: a tap that needs it goes as a `transport` in an `apply`.
- **State, not steps:** a route that exists, an `unroute` of one that is gone, a pause or a stop
  while nothing plays, `cancel_preparing` without anything to cancel: a success with
  `changed: false`. `resume`, `next`, `previous` and `seek` without a track are `not_active`.
- **The check and the change are one step,** so two clients that act at the same moment cannot both
  win.
- **`check: true`:** all checks and errors, no effect, no entry in the history. The answer has
  `wouldEnd: [routes]` and `wouldInterrupt: [inputs]`: players whose present music would stop,
  in every room that hears them. It is no promise.
- **A device that somebody else uses, or that is not found:** `route` is accepted and stays, with
  the reason `other_app`, `unreachable` or `not_taken`. **`playHere` is refused:** `output_in_use`
  if somebody else uses it, `output_unavailable` if it is not found.
  - **Nothing takes a device from somebody else, and nothing takes one by itself,** also not after a
    restart or on a timer. News from the device may change the reason, but start no sound. There are
    two exceptions. A device that was lost while it played, and comes back (section 5). And a device
    that was **missing** (`unreachable`) when a **live input or a bus** was sent to it: that sound
    starts by itself when the device is back and free, once there is something to hear. A `url`
    counts as live here, but only for 12 hours after the person's action (in an automation: after
    the first try); after that it waits for one, so that no radio starts days later in a room that
    had lost its power. Meanwhile it is `playing`, whatever its `whenUnheard` says, and is not
    removed if it is temporary; its route is `waiting` with `unreachable`, and it is neither fetched
    nor decoded; then it starts fresh. After the 12 hours it is `paused` with `no_output`, or
    removed if it is temporary. In a bus the same 12 hours count for it, and none for the bus. A
    paused player in a bus stays paused. A player waits for `play` if its only device was missing;
    if it plays elsewhere, it joins as in section 5. An `announcement` never starts late. If another
    app uses the device, from the start or meanwhile, nothing starts by itself, also not when that
    app has ended: the route stays with `other_app` until a person acts.
  - **Every `route`, `setRoutes`, `playHere`, and `transport` with `play` or `resume` looks again
    whether the devices are free now,** also if the route exists already, and connects if so
    (`changed: true`). That is how a person starts a route that waits. `play` and `resume` do it for
    all routes of the player, also those through a bus; if it has routes, but none of its devices
    can be had, they are refused with `output_in_use` or `output_unavailable`, so nobody waits for a
    sound that cannot come. **Only a `url` whose devices are merely missing is accepted,** and waits
    as above. A player without any route is accepted, and is then `paused` with `no_output`.
  - **If a book must first be copied,** the device is taken when the sound begins, not at the tap:
    for at most 15 minutes, the person's `play` covers that. If the device is not free then, the
    player is `paused` with `no_output`, nothing is taken, and the route shows why.
- A bus that would feed itself, directly or in a circle, is refused with `loop`.
- **AES3 (ST 2110-31) is never touched:** no gain, mute, fade or mix; `format_unsupported`.
- **New settings** of an established input or output (address, port) are not in this list. They are
  in section 13, because they cannot be undone together with others.

## 3. Transport, volume, news

- `transport`: an `input` and an `action`: `play` (with `source`, or without it: the same as
  `resume`, but see section 5 for a song that cannot be read), `pause`, `resume`, `next`,
  `previous`, `stop`, `seek`, `repeat`, `shuffle`, `cancel_preparing`. A live input cannot be
  stopped or paused; Stop in one room ends its route to that room.
  - **`pause` and `stop` by room:** they take `output` (an output or a group) in place of `input`,
    for an automation or a remote that means a room. The engine works out what is there and carries
    it out in one step, after the commands that it accepted before. So a request never reaches a
    player that has been replaced a moment ago. For several players: all or none.

    | Routed to the room, also through buses | `stop`: silence in that room | `pause` |
    | --- | --- | --- |
    | A player or a `url` | stops, in all its rooms | pauses, in all its rooms |
    | A live input | loses its route to this output; elsewhere it goes on | goes on, with the warning `live_goes_on` |
    | A created bus | loses its route to this output; elsewhere it goes on | the bus itself does nothing; what goes into it counts, each by its own row |
    | An announcement, also one that is still fetched | ends there, with its `duck`; it ends altogether if this was its last room | goes on, without a warning |
    | The `out` side of a crossfade there | that route ends at once, and nothing goes back to an earlier gain; its player is not stopped | nothing |
    | A plain `fade` on the route to this output, not on one into a bus | the fade ends, and the row of its input counts; the route of a player gets the louder end of the fade once the player is silent, so that the next music is not nearly silent | the fade goes on, and the row of its input counts |
    | What waits, joins or has no sender yet | the same as if it were heard, so it does not start later | the same |
    | A `play` or `playHere` for it that still waits | is dropped, also one for a group with this room; never one from the same list | is held, and ends paused at its place; a copy becomes `held` |
    | A `route` to it that still waits | is dropped with `cancelled`, or a player that goes on elsewhere would be heard here after the stop | is made, and counts as if it were heard: its player pauses, in all its rooms; a live input goes on and is heard here, with the warning `live_goes_on`, or `unsupported` if no player reaches the room |
    | Nothing, only what is stopped already, or for `pause` an empty bus | `changed: false` | `changed: false` |

    A muted route counts too, so a pause never depends on a volume. **`pause` is `unsupported` only
    if a live input reaches the room, directly or through buses, and no player does,** also no
    paused one; a stopped player does not count, unless a `play` for it still waits. Nobody shall
    believe that the room is silent. An input or a bus as `output`, by `id` or `ref`, is
    `not_found`. If the members of a Google speaker group are known, what goes to the group counts
    for each member, and the other way round; for live sound, a bus and an announcement, `stop` in
    one member then ends the route to the group, so all its rooms are silent, with the warning
    `whole_group`, and a client says so. If they are not known, and such a group plays now, but is
    not itself the `output`: the warning `may_still_play`. There is one warning in an answer of
    `transport`, and one in each result of `apply`. If there could be more, the first of these
    counts: `may_still_play`, `whole_group`, `still_silent_after_crash`, `members_unknown`,
    `live_goes_on`, `not_guarded_yet`, `not_saved_yet`, `age_missing`.
  - **`pause` while something is in `preparing`** is accepted, also for a stopped player: `copying`
    becomes `held`.
  - **`next` and `previous` name the track** that the person saw, `trackInstance`, and how many
    `steps` from it (left out: 1). The engine makes only the steps that it has not made yet from
    that track. So the same tap sent for two joined rooms skips once, `changed: false` for the
    second; two quick taps are first `steps: 1`, then `steps: 2`. If the track has changed
    otherwise, it is `stale_track`. Over the end is the end, unless it repeats. `previous` in the
    first 3 seconds goes to the track before, later to the beginning of this one; only the first
    step looks at that. A client waits for the news before it turns round. Without `trackInstance`,
    each request is one step.
    - **`next` with `item`,** without `trackInstance`: play this one of the list now, also from a
      paused or stopped player. Those before it are skipped. It plays already: `changed: false`. It
      is gone: `not_found`.
  - **`sleep`: the sleep timer.** It needs something that plays (`not_active`). `afterMs` counts
    from the wish; null ends the timer, and a new one replaces the old one. Then the engine fades
    for 20 seconds and stops, also if the client is gone. **What somebody does wins over it,** also
    over a timer that arrives late: `stop`, `pause`, `play`, `resume`, `next`, `previous`, `seek`
    and an `enqueue` that begins a sound end the timer, and a fade that runs. The fade is a level of
    its own, as with `duck`: volume and `gain` never change, so the next `play` is as loud as
    before. A book keeps the place where the fade began. `player` has `sleep: {leftMs}`; that it
    runs down is no news. **Only an engine that has it says `sleep` in `can`;** without that no
    client shows it, and it is `unsupported`.
  - **`seek` has `trackInstance` and one of these:**

    | Field | To |
    | --- | --- |
    | `positionMs` | a place in this file; past its end is its end |
    | `byMs` | from the wished place, not from what is still heard, so three quick taps of 30 seconds are 90. One tap is one request for each player, not for each room. At most one hour. In a book it goes on into the files before and after, and `trackInstance` may name any file of it that this player has played since the last `play`; otherwise it stays in the file. Before the beginning is the beginning |
    | `placeMs` | a place in the whole book; `unsupported` if the lengths of its files are not known |
    | `back: true` | the place before the last far jump, exactly; `not_active` if there is none |

- **`stillHeard` at an output: `{ms}`.** The stop or the pause has been carried out, but the device
  still has old sound that cannot be taken back. A client says "Stopping" as long as it is there,
  and only then "Stopped". `ms` is about how long, left out if nobody knows; that it runs down is no
  news. It ends when the device says that it is silent. That is a report, not a proof. An engine
  that cannot tell leaves it out.
- **`starting`:** accepted, and not heard yet. The rooms begin together, as soon as all of them are
  ready, one has failed, or 15 seconds have passed. `waitsFor` names the outputs that are not ready,
  and `startsInMs` says about how long it takes, once the moment is fixed; before that nobody knows
  it, and it is null. That it runs down is no news. **A `stop` or a `pause` meanwhile wins at once
  and for good:** nothing of this start is heard later. `start_now` begins without those that are
  not ready, which come in as in section 4; nothing to wait for: `changed: false`.
- **`byHand: true`** in `apply` and `transport`: a person asked for it now. A client never sets it
  for a timer, a rule or a program. It decides only about the kept places in books, never whether
  something is done.
- **Books and episodes** from a library that says so; later also folders that the owner marks. Never
  guessed from the length. These fields come in `track`, so always with the item:

  | Field | Meaning | Left out |
  | --- | --- | --- |
  | `skip` | `track`: show Previous and Next. `time`: show Back and Forward by `skipSeconds`, which send `byMs`. A word that is not known: `track` | `track` |
  | `skipSeconds` | always 30 for now | 30 |
  | `keepsPlace` | the engine keeps its place, and can write it down | false |
  | `partOf` | the title of the book, or of the podcast. `title` is that of the file, such as "Chapter 1", so a client shows `partOf` as the heading and `title` below it. Untrusted text, like every title | null: none, or not known |
  | `canGoBack` | `seek` with `back` works | false |
  | `placeBefore` | about where that is in the whole book, for "Back to 3:12:40"; null: "Back to where you were" | null |

  - **One place for each book, for the whole home,** also after a restart. `play` begins there;
    after a break of more than a minute, 5 seconds earlier; `resume` goes on exactly. It is the
    place that was heard, not the one that was prepared, and moves only after 3 seconds at a new
    place, or with a `stop` or `remove` after a jump; without a room the player stays paused there.
    A crash loses at most about 30 seconds. A book heard to its last 30 seconds begins anew.
  - If somebody listened on in another app of the library, that place counts. The library is told
    nothing.
  - **A far jump** leads more than 1 minute away from the last place where at least 1 minute was
    heard; several small ones count together, and `next` and `previous` too. `canGoBack` ends after
    5 minutes at the new place, after going back, and at the end.
  - `placeMs` and `placeBefore` are "about", because the lengths come from the library. Places are
    private: with `view`, never in `log`.
- **`finding` in `preparing`:** the engine looks for a far place, and this player gives no sound
  yet, whatever its `state` says. A client shows "Finding your place..." and Stop.

  | | `state` meanwhile | `stop` | `cancel_preparing`, or a place that cannot be reached (`failed`) |
  | --- | --- | --- | --- |
  | A book begins there | `stopped`; it plays by itself when found | the wished place is kept | the kept place stays |
  | A jump | `playing` or `paused`; `track` has the wished place, which stands still | the wished place is kept | `paused` at the last place that was heard |

  It is shown only after 1 second; until then the old sound goes on. A new jump replaces the search.
  A `failed` goes with the next `play`, `resume`, `seek`, `stop` or `cancel_preparing`. The silence
  is no lost room: `whenUnheard` does nothing, and all rooms begin together.
- **No room for a copy** (`error` in `preparing`): `source_no_space`, with `heldBy` if ending one of
  these books would make room: "There is no room for this book. These books keep their place on the
  disk: ..." Ending one is a `stop` for its `input`, and its place is kept. Without `heldBy`, the
  disk is full, or it is not known. `source_too_large`: this one is larger than all the room there
  is.
- **`volumeUnread`:** Cassist does not know the volume that was set, so the output starts quietly,
  at 35. If nobody ever set one, it starts at 50, without this mark. It ends when somebody sets a
  volume there, also through a group and also the same number. The 35 is not saved. This is only for
  outputs whose volume Cassist applies itself: for a device with a volume of its own, what it
  reports counts, and until then the volume is null. **Cassist never raises the volume of a device
  by itself.**
- `output`: `percent` (volume of an output or a group), or `correctionMs`. **A step of a slider that
  goes down has `onlyDown: true`:** it never makes any room louder. A room that is quieter already,
  because somebody else turned it down meanwhile, stays as it is. It never carries `expect`. One
  that goes up has `expect` with what was shown when the finger went down, the same in every step:
  this output, or the group and each of its outputs, every bus that leads to one of them, also an
  empty one, and the inputs that were shown there. So nobody makes a sound louder that he has not
  seen. It is compared only if the step would make a room louder. `setVolume` in `apply` has
  `onlyDown` and `from` too. **`setRoute` has `onlyDown` with a `gain`,** for the level of one sound
  in a room: it never raises it above that of now, never ends a mute, and does not go together with
  `mute`. The level is then the lower of this one and that of the moment. **If a `fade` runs there
  whose end is not above that level, it goes on from it,** to its end, in the time that it has left.
  The `out` side of a crossfade is such a one. Any other fade ends at that level. A `correctionMs`
  outside `correctionRange` is `invalid_request`; if that range is null, `unsupported`.
- **A step up never jumps.** A volume changes no `revision`, so `expect` does not notice that
  somebody has turned a room down meanwhile. So a step up also has `from: {OUTPUT: PERCENT}`, one
  value for each output, also for a single one; for a group every output of it whose volume is
  known, never the number of the group.
  - **The value is what Cassist last told this client for that output,** by the answer to its own
    step or by news, whichever is newer, never the number that it asked for. News counts only once
    the client shows it to the person: while a finger holds a slider, which then does not follow the
    news, it stays the value at finger down, or what the answer to the own last step said. An answer
    to an older step no longer counts once the client has sent a later one for this output. **If
    news about the volume came between a step and its answer, the client cannot know which of the
    two is newer:** it then takes the quieter one as `from` and shows it, also under a finger. If
    the news is quieter than the answer by more than 2, somebody else has turned it down: steps up
    that still wait are dropped, also the last one of a finger that has left, and only what the
    person does from then on counts, from that volume, as after `stale`.
  - If one of them is quieter now by more than 2, nothing is set: `stale`, `id` names the output,
    and `current` has its `volume` too. A louder room is no reason. The 2 is for rounding; a
    measurement may change it. One that is missing, although its volume is known: `invalid_request`.
  - `volumes: {OUTPUT: PERCENT}` in the answer names, for every output that the step was about and
    whose volume is known, what it was set to, or what it has if the step left it as it was, for
    example with `onlyDown`. A repeated answer has it too. A device with a volume of its own can
    report something else later; then that counts. Until it has reported, the engine compares `from`
    with what was set, and a client shows that and does not jump back. If it reports the old value
    again, because it knows only coarse steps, the next press in the same direction asks for one
    step more than the last one did, with `from` as told: so nobody gets stuck. A press in the other
    direction counts from what it reports. A device that could not be reached is not named.
  - **A client has at most one step up under way for each output,** and a group counts for all of
    its outputs. More presses of a button meanwhile are added up and go as one step after the
    answer, with the `ageMs` of the last press; of a slider only the newest position goes. As long
    as the finger is on it, that is a wish of now, without `requestId` and `ageMs`; the last
    position after the finger has left has both, with the time since then, which is next to nothing
    if it did not have to wait. Turning down, mute, `pause` and `stop` never wait. An absolute value
    waits for no answer to a step up either; only in a page one that raises waits as said under
    `requestId` for what makes sound. All of these drop the steps up that still wait. After `stale`,
    or without an answer in time, those are dropped too, and the client begins again from `current`
    or `state`: the person sees the volume of now and presses again. **The same holds if the answer
    to a step down says that the loudest of these outputs is quieter than was asked, by more than
    2:** then somebody else has turned it down. A finger that is still on the slider goes on from
    the volume of now, by the way that it moves from there; its place on the slider does not count
    any more.
  - **A client that gets only an absolute value,** such as an automation or a slider of Home
    Assistant, sends it as it is, without `from`, `expect` and `onlyDown`: a new wish. Said openly:
    it can make a room louder that somebody has just turned down. The same is the way for a group so
    large that `from` and `expect` do not fit into 8 KiB, with ids of 22 characters more than about
    100 outputs: a client offers no steps up there, only a value to choose.
- **Volume of a group:** the volume of its loudest output. Setting it changes all in proportion: 40
  and 20 become 60 and 30. The engine remembers the proportion, also at 0, so nothing is lost by
  turning down and up again. Each output has one remembered value, for all its groups and without
  rounding; every setting above 0 replaces it, and so does setting the output alone. Nobody gets
  above the number that was set. If all are at 0 and no proportion is known, all get the same. An
  output whose volume is not known is left alone; if none is known, `volume` is null, and setting it
  is `unsupported`. Each output keeps its own volume, which can be set alone.
- **`details`:** an input or output; its `health`, counters since it was opened as `{key, label,
  value}` (`frames_lost`, `frames_late`, `silence_ms`, `stalls`, `connections`, `clock_error_ns`
  ...), and the last events as `{time, event, listener, reason, value}`. Whole numbers only, with
  the unit in the key. It stays on this computer; reports to us are a separate choice of the owner,
  off by default. For "what is wrong with this speaker?". No names, titles or addresses, except
  `refused` (section 6), and for whoever has `setup`: `hearing`, the sender that an input listens to
  now, and `others`, up to four devices that also send there and are not heard, each `{address,
  known, name}`. An address is no proof of who sends. Everybody sees only the word `other_sender` in
  `health`. To change it, a person sets `source` of the line.
- **`state`:** everything at one moment: `{engineInstance, at, setupAt, inputs, buses, outputs,
  groups, routes}`, in pages that belong together, each at most 64 KiB. `at` is opaque. The engine
  keeps the moment for 30 seconds after the last page, for 4 readers of each client; then
  `cursor_expired`. A position is measured when its page is sent.
- **`changes`,** for HTTP programs and agents, so that nobody has to ask again and again: `{at,
  timeoutMs}` answers when something is newer, or after `timeoutMs` (left out: 25 seconds; at most
  55): `{from, at, changed: {inputs, buses, outputs, groups, routes}, removed: {the same}}`. Without
  news, only the same `at`. `resync: true`: read `state` again. It comes too after a restart, or if
  the news is more than 64 KiB. The engine keeps nothing for it: several calls at a time, each with
  its own `at`, are fine. **With `timeoutMs` 0 it answers at once,** with only `at` if there is no
  news. That is for a single look, not for asking again and again.
- **`browse`:** the library in pages, with the rules of today: one root, entries `{id, kind, title,
  lasting}`. `lasting` says whether the `id` may be stored. `kind` is `folder`, `track`, `book` or
  `episode`. A book or an episode that was begun has `placeMs`: about where it goes on, in the whole
  of it.
- **`search`:** names in the music folders and on the music servers.
  - `sources` has one entry for all music folders together, and one for each server. Without
    `source` the answer comes when all are ready, at the latest after 1 second. **What is not ready
    then goes on in the engine,** with `state: "searching"`. The same `text` with this `source` gets
    that result, after at most 4 more seconds. So a slow server holds up nothing, and is not asked
    twice. `reading`: the names of the folders are being read for the first time. `failed`: with
    `error`, and with what is known here, such as finished copies.
  - **A new search of the same client ends its old one** (`cancelled`), also our request to the
    server. The same `text` with a `source` ends nothing. A text of only spaces is
    `invalid_request`. A client waits 300 ms after the last key, and sends nothing for an empty
    field.
  - `items` are those of `browse`, with the same ids. `in` is only to show.
  - **`match` gives one order for all sources:** `exact`, `begins`, `word` (a word in it begins so),
    `contains`, `related` (only the person, the series or the podcast fits). An open word; one that
    is not known counts as the last. Then by title, then by `id`. Capitals, accents and spaces at
    the ends do not count: "cafe" is `exact` for "Café". Whoever shows one list, or lets a voice
    take the first one, sorts by it across the sources; at the same word, music folders come first.
  - What a server finds at all is up to the server. At most 20 from each source at first; the
    folders give more with `cursor`. **`truncated`: there are more, and they cannot be paged,** or
    its answer was too large. The best one can be missing then: "There are more. Type more letters."
  - Searched are names of folders and files, and on a server titles, series and people. Not searched
    is what stands inside music files.
  - **Cassist writes no search text to any log,** and no error repeats it. Other programs may, such
    as the server or a proxy before it.
- **The answer of `apply`:** `{changed, results: [{changed, id, warning}]}`, one result for each
  change, in order. In a result, `changed` is left out if it is true, and `id` and `warning` if they
  are null, so `{}` means: done. The `changed` of the whole answer, and that of every other command,
  is left out in the same way. `warning` is `{code, message}` with a fixed sentence. `id`: for
  `playHere` the player; for `create...` what was made; for `route`, `setRoute`, `unroute` and
  `fade` the route; for `enqueue`, `moveQueued` and `dequeue` the player; for `crossfade` the new
  route; else what was named. For changes of routes on a group it is null. **With `forUndo: true`**
  the answer also has `began: [route ids]`, `ended: [{id, from, to, gain, mute, reason}]` and
  `revisions: {ID: REVISION}`, the new ones of all inputs, outputs and buses that the list changed.
  An Undo takes back only these, with `expect` from these `revisions`. A route that ended with the
  `reason` `silent_after_crash` is not brought back by an Undo, because it would be heard: the
  client says so and offers "Turn on here". In `stale`, `current` has for an input its `state`,
  `outputs` (the rooms that it reaches) and `revision`. **`silenced: [output ids]`** always names
  the outputs in which a `stop` ended what was heard, and nothing is heard afterwards; left out if
  there is none. A repeat has it too. `transport` has the same.
- A new `delayMs`, `forMs`, `syncInSeconds`, position or `leftMs` of a fade is no news if only time
  has passed. **A jump of the position is news:** a seek, a pause, a stall (section 11). `setupAt`
  in `state`, `changes` and `watch` is opaque and changes when the setup changed: whoever has that
  right reads the setup again. It is news too, then without lists. With it come, for every client:
  - `offersWaiting: true`: something was found in the network that nobody has added or left out.
    Without `setup`, a client says only: "Speakers were found. Ask the person who set up Cassist to
    add them."
  - `settingsKept`, only if something is wrong: `newer_format`, `damaged_on_trial` or
    `not_reachable`. **The engine then works from memory, and settings are lost at its next start.**
    Music, volumes and routes go on. New routes, temporary inputs such as an announcement, and the
    player that a `playHere` needs are still made, with ids that need no disk. They are not
    `temporary` for this reason, so `ifBusy`, `replace`, `setRoutes` and the time after which
    something goes treat them as usual. The answer then has `saved: "not_on_disk"`, one word for the
    whole list, and so has every later `apply` that names such a thing, also after the disk works
    again. Such a route and such a player have `notOnDisk: true`, so that every client sees it, also
    after a reload. An input that somebody wanted `temporary`, and its routes, do not have it. What
    was made so holds now, and is gone after a restart, also if the disk works again before that.
     A client says so once, and again only if saving has worked in between, so once for each
    time that `settingsKept` is there: "This works now, but Cassist could not save it. After a
    restart of Cassist it is gone." After that it only shows quietly at the route: "Not saved. Gone
    after a restart of Cassist." For an input that somebody wanted `temporary` it says nothing. No
    client can see it by the form of an `id`. Only lasting set-up is refused with
    `settings_not_kept`: a `createInput` that is not temporary, `createBus`, `createGroup`, and what
    section 13 changes. Every client says so as long as it lasts; it can come and go while the
    engine runs.
- **`watch`,** for our apps: one for each connection, `{from, at, changed: {...}, removed: {...},
  more}`. A new one begins with an empty list. The first message without `more` comes when
  everything was sent that existed at its beginning; from then on, both ends of every route are
  known to the client. **Changes within 100 ms go together;** the first after quiet goes at once.
  The engine sends at most 10 messages a second and 16 KiB each, so that acknowledgements never
  break a limit. A larger change is split, with `more: true` until all of it was sent. Things come
  before the routes that need them, and removed routes before removed things. A client that has not
  acknowledged for 10 seconds, or for which too many removed ids would have to be kept, gets
  `watchEnd` with `resync_required`: begin again after 1 second, then after 2, 4 and so on up to 30.
- **Going on where it was:** `watch` with `at` and `engineInstance` gets only what changed since
  then, with `resumed: true`. **The `at` must be the last one that came without `more`;** a client
  keeps that one apart, because the connection can end in the middle of a split change. If the
  engine is another instance, does not reach back that far, or the `lists` are others, **it sends
  everything, never a part,** without `resumed`, and the client forgets what it had. The engine
  keeps nothing for a client that is away, only one list of removed ids for all, at least 1,024. So
  a page or an app that nobody sees closes its watch and its connection.
- **Only what is wanted:** `lists` in `state`, `changes` and `watch` names the lists. Left out: all.
- **`requestId`** (1 to 64 characters) in `apply`, `transport` and `output`; our apps always send
  one, a new one for each new action, with the `engineInstance` that they saw then. Both are kept
  together.
  - The engine keeps the answer for 10 minutes. The same id and content (`ageMs` and `ask` do not
    count) from the same client gets it again with `repeated: true`, and nothing happens twice.
    While the first is still running, the second waits for the same answer, or gets `still_working`
    when its time is up. Work that has begun is never refused because somebody asked or repeated.
    Other content: `request_id_reused`.
  - **Once work has begun, the id stays, with its true outcome,** also if the client already got
    `deadline_exceeded` or `unavailable`. `cancelled` is always kept, so a repeat never starts what
    a stop has dropped. Not kept are only refusals from before the work: `rate_limited`,
    `invalid_request` because `ageMs` is missing, and `unavailable` or `deadline_exceeded` without
    any effect.
  - With an old `engineInstance`: `outcome_unknown`.
  - **`ask: true`** only asks, and nothing is done: the first answer, `still_working`, or
    `not_received`, which means that it never arrived. After `not_received`, a repeat needs a
    greater `ageMs` than the question; anything else was sent before it: `cancelled`, also a `stop`,
    since the client has already been told that it was not done.
  - **A client repeats by itself only within 10 seconds of the person's action** (without a person,
    as in an automation: of the first try), with the same id, content and `engineInstance`, as the
    same paired client and on the same way: never first at home and then through the cloud. Music
    that begins minutes later would surprise people. **No answer after 2 seconds: it asks,** and
    after `still_working` again, a second later.
  - **`ageMs`, the time since the wish, goes with every `requestId`:** at the first try what the
    client itself needed, mostly 0 to a few, and the time that has passed with every repeat, every
    `ask`, and a wish that did not leave at once, because it waited for a connection or behind
    another request. Only a `check` has none, also where it has a `requestId`, and nothing of this
    holds for it. **If it is missing, only what makes it quieter is done,** by the last row of the
    table, with the warning `age_missing`, in `apply` at the first result; anything else is
    `invalid_request` with `field: "ageMs"`, nothing is done and the id is not kept, so the same
    request may come again with it. An `ask` without it is always `invalid_request`. The warning is
    for whoever writes the program: a client shows it to nobody.
  - The engine looks for the id first: if it knows it, that answer counts, also without `ageMs`. If
    it does not know it, and something newer was wished for the same thing, nothing is done:
    `newer_command`. **A client always says so to the person,** for example: "Not played: somebody
    has done something else there since."

    | Command | What counts as newer |
    | --- | --- |
    | `play`, `playHere`, `resume`, `next`, `previous`, `seek`, `crossfade`, `enqueue` that begins a sound, and what begins a route or connects one that waits, also with `setGroup` | One of these, or `pause`, `stop`, `cancel_preparing` or the end of a route, for one of its rooms or for its player; also one with `changed: false` |
    | A greater volume or `gain`, also with `fade`; `mute: false`, and a `fade` with `gain` on a muted route, which ends the mute; `repeat`, `shuffle` | The same value of the same output, route or player; for a group, of one of its rooms |
    | `sleep` | Another `sleep`, or `stop`, `pause`, `play`, `resume`, `next`, `previous`, `seek` or an `enqueue` that begins a sound, for the same player |
    | Any other `enqueue`, `moveQueued` | A `play` with a `source`, or a `dequeue` with `all`, for the same player |
    | **`stop`, `pause`, `cancel_preparing`, `dequeue`, `unroute`, `remove`, a `setRoutes` that begins no route and connects none that waits, `mute: true`, a smaller volume or `gain`, or one with `onlyDown`** | **Nothing: what makes it quieter is always done,** to what is there when it arrives, also if that is newer |

    - The times of the wishes are compared: when the engine accepted it, less its `ageMs`. For two
      commands of one connection or one stream of a browser, it compares only what the client says:
      `sentMs` less `ageMs`. So a Play that the Stop of the same page has overtaken starts nothing.
      One without `ageMs` counts as 0 old. **If two times are the same, the one from the last row
      counts as the newer one,** except over one WebSocket, where the later one in the order of
      arrival is newer. **In the first row, a wish of another client from up to 5 seconds before
      counts too,** because it may have been on its way: in doubt it is silent. **A command with an
      `ageMs` of less than 100 and without a delay is a wish of now: nothing that came before it
      over another connection or stream is newer,** so a Play right after somebody's Stop plays.
      **That allowance is the engine's alone: a client always sends the real age, also 1 or 40, and
      never rounds it to 0.** Otherwise the older of two wishes can look newer than the other one
      within its own connection, and the wish that counts is refused.
    - Its rooms are those that it reaches when it is accepted: through all buses, each room of a
      group, and the known members of a Google speaker group and that group itself.
    - Greater and smaller: than the present value when it arrives, for a group, than the volume of
      the group. **While a fade there goes down, also the `out` side of a crossfade, another `gain`
      or `fade` for that route is never the last row,** for it could stop or delay what is getting
      quieter: an older one gets `newer_command`, and one without `ageMs` is `invalid_request`.
      `onlyDown`, a `mute: true` that holds at once, and taking away are done all the same. A
      `route`, a `play` and a `resume` count as starting sound, also where they change nothing.
    - **Every change in a list, and every part of a change, is held against each row that it belongs
      to; if one of them is refused, the whole list is.** Only if all of it belongs to the last row,
      it counts as that; changes that touch no sound, such as `rename`, do not matter there. **The
      engine also compares the whole before and after:** if a list whose changes all belong to the
      last row would still make a line sound or get louder, it does not count as the last row, such
      as an `unroute` and a `setRoutes` that together bring a muted line back without its mute. The
      end of an announcement, after which the music is as loud as before, does not count as louder
      here. So a late list with a Stop and a Play in it does nothing at all, and a client then says
      that nothing was stopped either. **What must always act, a stop, a mute or a lower level, is
      sent alone.**
    - **Late** is what is above 10,000, what has no `ageMs`, and what is older than another wish for
      the same route, or for the crossfade that it is part of, also where that does not count in the
      table. What a late command from the last row would raise elsewhere, such as the `out` side of
      a crossfade whose `in` it takes away, stays as it is at that moment.
    - Above 10,000 it only asks, except for the last row. That is no leave to repeat for longer: 10
      seconds hold for a client in every row.
    - A delay in the network is added to `ageMs`, if the client says when it sent the command:
      `sentMs`, section 9. Without it, a command that was stuck is carried out when it arrives, also
      after somebody's `stop`.
  - **Which older ones a client sends again.** After a later command of its own for the same room or
    player, it only asks for the older one, and drops one that has not left yet. **An older `stop`,
    `pause`, mute or taking out of a room goes again nevertheless, as long as nothing newer of its
    own starts, moves or raises sound in that room:** a Stop too many costs one press of Play; one
    too few plays on where perhaps nobody is. A volume counts as raising here only if it is a step
    up, with `from` and `expect`, never an absolute one. If something newer does, it only asks for
    the Stop too, or drops it if it has not left; and if it was not done, it tells the person, with
    a button for it there. An older volume never goes again; the client only asks.
  - **A page waits before it makes sound,** because its requests go over several connections, and an
    earlier one can arrive last: what starts, moves or raises sound goes only when its own earlier
    commands for these rooms and players have an answer, also one to an `ask`, or after at most 1.5
    seconds. Meanwhile it shows that it waits. This holds also for an absolute volume above the one
    that is shown; of several only the newest goes. What makes it quieter never waits. Said openly:
    an earlier Stop that is stuck for longer can end the new sound; one more press brings it back.
    Over WebSocket nobody needs to wait: there the engine does everything in the order of sending.
    **For a program over HTTP: if the order matters, wait for the answer.**
  - **After that it only asks,** and shows the truth. From 9 minutes on, or with `outcome_unknown`,
    it reads the state, says "not sure", and never repeats: close to 10 minutes, `not_received`
    could be untrue.
  - The engine keeps at least 256 answers for each client. If there are more, it drops the oldest
    answers, **but keeps their ids** for the 10 minutes, at least 8,192: only such an id gets
    `outcome_unknown`. A new id is always taken, or gets `rate_limited` if even the ids are full; a
    `stop` is taken even then, also a repeated one, as long as the engine is sure that it has not
    run yet. **If it has no room for the id of such a `stop`,** then for the next 10 minutes it can
    no longer judge any `stop` of this client whose id it does not know, also once there is room
    again. For that one, "the id stays" does not hold. **A `stop` whose id the engine can no longer
    judge, because old ids had to go, is carried out if its `ageMs` is less than 100 or missing, and
    it had no delay:** then it is a new press, since a client asks or repeats only after a second or
    more. Otherwise it can be the repeat of an old one, and gets
    `outcome_unknown`, so that it cannot silence new music. This is only for `stop`, never with
    another `engineInstance`. An `ask` for such an id does nothing either, and gets
    `outcome_unknown`.
  - A slider sends at most 10 values a second, and always the newest. Its steps need no `requestId`,
    although our apps otherwise always send one; only the last value has one; without a `requestId`,
    no `engineInstance` is needed either.
- **One transport command at a time for each input,** and one volume for each output. The next ones
  wait in order, at most 4, then `rate_limited`. One that has waited 10 seconds is not begun:
  `cancelled`. **A `stop` is always taken: it also drops every `play` for this input that still
  waits,** for example for slow storage, also one from an `apply`. If that one has no answer yet, it
  gets `cancelled`. **Commands for one input are carried out in the order in which the engine
  accepted them,** whoever sent them. **Over one WebSocket, that is the order in which they were
  sent,** also if the first has no answer yet: volumes, play, stop and routes, also for a room that
  is reached through a group. So after all rooms to 90 and then the kitchen to 10, the kitchen has
  10. Answers can come in another order, and what is heard can follow later.
- **The aim: a mistake of a client can only make it quieter, never louder.** So what makes it
  quieter acts on what is there when it arrives, also if somebody wished that after it, or the same
  page did. And an older command that starts, moves or raises sound never undoes a newer Stop, mute
  or lower level. Four limits are known. Over two connections whose clients send `sentMs`, a Play
  that was sent normally up to 2 seconds before a Stop, and arrives after it, can still begin; the
  longer its connection was silent, the more, for example up to 8 seconds after four hours (section
  9). To that come the up to 99 milliseconds that the client itself may need before it sends.
  Another Stop ends it. A command without `sentMs`, from a program over HTTP or a page that has no
  stream at that moment, says nothing about its delay: if it was stuck, it counts from its arrival,
  also after somebody's Stop. And an absolute volume from a client that does not know the volume of
  now can raise it. The fourth is no mistake of a client: after a crash or a power cut, what was not
  saved yet can be lost. After a power cut live sound can then come back by itself, at the level
  that was last saved. After a crash too, if the note in memory failed; otherwise it stays silent
  (section 5) until somebody turns it on, and then has that level. A `mute: false` from before a
  `stop` begins nothing: in a stopped room it changes only the mute. A `stop` in an `apply` does the
  same when the list takes effect. **A `stop` is carried out at once, also if the disk is slow.**
  Its answer waits at most 2 seconds until that is saved; after that it is a success with the
  warning `not_saved_yet`. If nothing could sound by itself after a restart, a `stop` has no
  such warning, also if it is not saved yet: the route can then be back, silent, with the level that
  was last saved. **If the engine could not note in memory either that something is not
  saved,** section 5 cannot help after a crash, and the word is `not_guarded_yet` in place of
  `not_saved_yet`. **An `apply` waits in the same way** if it makes live sound quieter: with `stop`,
  `unroute`, `setRoutes`, `remove`, `mute: true` or a smaller `gain`. If that is not on the disk in
  time, it has `saved: "still_saving"` for the whole list: done, but not on the disk yet. After a
  crash or a power cut the change itself can be lost. After a crash live sound stays silent all the
  same (section 5), unless the note in memory failed too; whoever then turns it on hears it as it
  was last saved. If something in the list is `not_on_disk`, `saved` says that. **If the note in
  memory failed, an `apply` has the warning `not_guarded_yet` too, whatever `saved` says:** at the
  first result that made live sound quieter and has no warning that goes before it. If each of them
  has one, it is missing: a known gap. `not_saved_yet` never comes in an `apply`; `saved` says that.
  **`still_saving`, `not_saved_yet` and `not_guarded_yet` speak of the moment of the answer.** No
  news says that it is saved now, and a client does not ask for it: it shows the sentence only
  together with its message about this change, and both go together. If saving does not work at all,
  `settingsKept` comes, and that is news.

## 4. The aim for outputs

**An output's sound runs forward and does not falter, whatever is changed elsewhere:** a new source,
a seek, a lost input, a new route, a fade, an input that is restarted, an error in another output.
It never jumps back, stops or clicks because of it. Where there is no sound, the engine sends
silence in time.

What this does not cover, said openly: the output's own device or network failing, a computer
without power left, and the way a device handles its buffer. **This is the aim of the design.
Nothing of it is measured yet,** so no text for users may promise it. Where it and sync cannot both
be had, not faltering wins, always.

**Adding a room must not disturb the others,** also if the new output needs its sound earlier (a
longer *lead*). The design:

- **Files, books, URLs of finished files:** the engine prepares the sound some seconds ahead. The
  new output gets what is due then, comes in at the right moment, and the others notice nothing. The
  price: a seek, a pause, a next, and also a change of `gain` or `mute` and the begin of a `fade`,
  are heard only after the lead of the slowest output on that bus. If a live input is routed into a
  created bus, the whole bus counts as live.
- **Live inputs cannot be read ahead.** A longer lead is a longer delay for everybody. So an input
  has `lead: {ms, setBy}`: what is in force, and whether it was `learned` or set by the `owner`. The
  engine learns how much each kind of output needs, and gives it to a live input that is routed to
  such an output, from the start. What the owner set with `setInput` always wins, for example a
  short one for a microphone; `null` gives it back to the engine. **A new lead is not heard as a
  jump:** it holds at once for outputs that join later, and those that play glide to it, or wait for
  a silent moment (section 10). If a new output needs more than there is:
  - `ifLate: "adjust"` (default): the others go on untouched. **The new output stays silent until it
    is in sync,** with `sync: joining` and `syncInSeconds`.
  - `ifLate: "play_late"`: it plays at once, but not in sync, `sync: out_of_sync`. Whoever hears two
    rooms hears an echo.
  - `ifLate: "gap"`: one short gap in all outputs of this bus, and then sync. Only when somebody
    asks for exactly that.
  - `ifLate: "refuse"`: `lead_too_long`, for example for a microphone.
  - **An output with `exactSync`** cannot play with others in exact sync: `cannot` for good, until
    its software changes; `not_now`, because Cassist's page could not be loaded there this time. Its
    route waits with `no_exact_sync`, unless `ifLate: "play_late"` came with it, or its line has
    `withoutExactSync` (section 13). Then it plays `out_of_sync`. **Alone it plays anyway;** a
    second room that joins then is `out_of_sync`. With `cannot` a client offers no new start for
    that, because it would not help; with `not_now` it offers "Try again in sync".
    `device_loads_nothing`: the speaker could load neither Cassist's page nor another one.
  - **The words of `sync`:** `joining`: still silent, comes in later. `adjusting`: audible, while it
    shifts a little; the rooms that glide for a new one can say so, and a client need not show it.
    `out_of_sync`: audible and not together. `unknown`: nobody can measure it. `in_sync`: only if it
    was measured. **No client shows anything but `in_sync` as in sync,** and `syncInSeconds` can be
    null.
  - **How long it takes:** about 20 minutes for one second. The limit is a change of speed of 0.1 %
    in all (after [Micheyl and others 2006](https://pubmed.ncbi.nlm.nih.gov/16839723/), from a
    summary, not the paper). The engine may use a silent moment, such as the one between two songs,
    to catch up at once in all rooms. So `syncInSeconds` is at most the time that is left, and can
    suddenly be 0. The rules for the engine are at the end of this text. Nothing of this is built or
    measured.

## 5. How long things last

- Inputs, buses, outputs, groups, routes and their ids are kept over a restart, temporary inputs are
  not. A fade that ran is at its end.
- After a restart, players are stopped, and a routed live line sounds again by itself, except after
  a crash (below). **A speaker that somebody else uses is never taken.** A speaker that is free, but
  that the engine would have to *take*, such as a Cast device, is not taken for a live line after a
  restart either: the route stays, with the reason `not_taken`, until somebody plays or connects it
  again, also if it was missing before.
- **After a crash in which something that makes live sound quieter was not saved yet,** such as a
  `stop`, the engine cannot know which live line somebody had turned off. So every route that begins
  at a live line stays, also one into a bus, but is silent: `waiting` with the reason
  `silent_after_crash`. What else plays in that bus is heard. After any other crash nothing is
  silent for this reason. If the engine could not even note that something is not saved
  (`not_guarded_yet`), it cannot know of it after the crash, and the line can be heard again; that
  is why the warning says so. `mute` and `gain` are as they were last SAVED. So what somebody muted
  or turned down right before the crash can be missing, also with that note, which only says that
  something was not saved, and not what. A client never shows such a route as muted by somebody. It
  says: "Cassist ended unexpectedly, and turning something off may not have been saved. So this is
  silent until you turn it on.", with one button that sends an ordinary `route` for this pair.
  - **Only a new command that sends exactly this line there ends it, and only with a `requestId` and
    the present `engineInstance`,** whoever sends it, a person or an automation: a `route` for this
    pair, a `route` of the line to a group with this room, for each room of the group, or a
    `crossfade` with the line as `in`, at its `to`. It also counts behind a `setRoutes` in the same
    list: a client in which a person or an automation chooses what a room plays always sends both,
    for each live line that was chosen, and only for a choice that is made now. It does not first
    look whether the line is silent, because right after a restart its picture can be old; if it is
    not silent, the `route` changes nothing. It must have been wished after this start of the
    engine, and a `route` with `mute: true` does not count. Nothing else ends it: no `setRoute`,
    also not with `mute: false`, no `setRoutes`, no `setGroup`, no volume, no command for another
    line or room, and no further restart. An `unroute` takes the silent route away; if a person or
    an automation then sends the line there anew, that is an ordinary route and is heard. In one
    list it is not: a pair that was silent before the list and is there after it stays silent,
    unless a `route` or a `crossfade` in this list fulfils the conditions above. A command that
    wanted sound and left the line silent, because one of the two was missing or it is older than
    this start, is a success with the warning `still_silent_after_crash` (an old `engineInstance`
    gets `outcome_unknown`, as always). A client then asks the person whether the sound is wanted
    now; it never sends the old wish again with new details by itself. In that answer `changed` is
    false unless something else was changed, such as the gain. So a script of one's own over HTTP
    needs both too, and `ageMs`. After it, a route that somebody had muted is still muted, and a
    client says so. If the line goes into a bus, the pair is line and bus, so the reason stands at
    that route and the button at the room sends it: the line comes back in every room of that bus,
    and a client says so before the tap.
  - **No client sends a `route` by itself,** neither after a reconnect nor after a new
    `engineInstance`: it shows what `state` says. The engine cannot tell such a `route` from the
    wish of a person. An AI agent sends it only if the person asked for that sound in the
    conversation.
  - The sound comes back slowly, never at its full level at once.
- **A player that nobody hears:** `whenUnheard`. `pause` for files and books: `paused` with
  `no_output`, and it goes on only when somebody presses play. `continue` for inputs of the kind
  `url` and `announcement`. A `player` that plays an address has `pause`: it stops to fetch, and
  goes on with what is sent then. A bus that goes nowhere does not count as hearing, nor does a
  route that waits for its device.
- **A device that is lost while it plays,** such as a speaker that drops out of the Wi-Fi:
  - Other rooms with the same sound go on without a break. When it comes back while that sound still
    plays, it joins again by itself, in sync, if nobody else uses it.
  - If it was the only one that was heard, 10 seconds pass first. If it is back by then, the sound
    goes on. If not, the player is `paused` with `no_output` at the place that was last **heard**,
    and goes on only when somebody presses play. A live input comes back by itself with the device,
    if that is free, and so does a `url`, for 12 hours from when the device was lost.
  - This holds only for a route that was heard, and until the sound ends, somebody stops, pauses or
    changes it, or the engine restarts. If another app takes the device meanwhile, the route waits
    with `other_app`, and does not come back by itself.
- **When the music itself cannot be read,** the player never takes that for the end of a song. It is
  `paused` with a `reason`, keeps its list and its song, and stands at the place that was last
  **heard**. It does not run on through the album, and **nothing starts by itself when the drive is
  back:** somebody presses Play.
  - **This stop works like the Pause of a person** in everything that this section does not say
    otherwise: a copy or a search that would start by itself is `held`, a list only takes `end` and
    `next` by itself, `playHere` finds the player not idle, a song that was already fetched does not
    begin, and a speaker that comes back within its 10 seconds starts nothing. In a crossfade, `in`
    has then ended in another way: `out` goes on (section 2). If it is `out`, `in` goes on alone. If
    both come from the same drive, both end so, a moment apart. Said openly: a drive in the network
    that just does not answer is noticed only after about 15 seconds. If the crossfade is over
    before that, it has ended as usual: `out` is gone, `in` is paused, and neither side is heard.
    `stop` is no `changed: false` here: the player is `stopped`, the `reason` goes, and the list
    stays.
  - **The drive, or the way to it, is lost:** the player stops when the sound that was read already
    is over. If a drive in the network just does not answer, that can take about 15 seconds of
    silence more. `resume` is in `can`. If it is still lost then, `resume` is refused with the same
    word; otherwise it goes on at that place.
  - **Which word:** *the folder* here is the music folder that somebody added, not one inside it.
    **It is looked at first, before the song.** It cannot be found, or is empty and was not before,
    or the drive answers with an error when it is read, as after a stick was pulled out:
    `library_gone`. So it is too if the song's own folder inside it is empty and was not before,
    since another drive can be connected there. It is there, but another one than before, and the
    song is not in it: `library_changed`. The drive does not answer in time, as one in the network
    without its cable: `library_io`. The way to the folder has a link in it now: `path_refused`.
    Cassist may not open it: `permission_denied`.
  - **Only one file is bad, missing or not allowed,** and the folder is well and the same as before:
    it is skipped, as always, and `skipped` names it with `file_damaged`, `file_missing` or
    `permission_denied`. If reading an open file fails, the engine reads it once more at another
    place. If that works, only this file is bad; if not, the drive is lost. `file_damaged` is a file
    that ends too early, cannot be decoded, has such a bad spot, or is no ordinary file any more,
    also a link in its place. **The third in a row stops the player,** with the word of that one; it
    stays the present song and is not in `skipped`. The same if the list ends before the third, and
    no song reached its real end since the first of them: also a list of one song. With `repeat`
    too, the list does not go round. This goes before `failed`, with which such a list ends in
    section 11.
  - The row counts songs in the order of playing, each once for the player, however many rooms hear
    it, and not one that was only fetched early; a part of a book is a song here. A song that was
    heard to its real end begins it anew, and so does every `play`, `next`, `previous` or `resume`
    of a person. It is not the `count` in `skipped`.
  - **A song that was playing and is opened again,** after a long pause or when a drive has come
    back, is never skipped: if it is missing, the player stays there with `file_missing`. If it is
    another file now: `file_changed`. **No kept place counts for another file,** also not after a
    `stop`, or when somebody chooses the book anew: it begins at the start of that file, and the
    kept place stays until 5 seconds of it were heard. Cassist knows a file again by a mark that it
    kept with the place. If it could keep no new one, an older mark counts, with its own place. Only
    without any mark it begins from the start in the same way.
  - For `file_damaged`, `file_changed` and `file_missing`, `resume` is not in `can`, since trying
    again does not help; it is refused with the same word. `play` without a `source` tries this
    song, or this part of a book, from its start: only here is it not the same as `resume`. If that
    fails too, the player stays there. Otherwise a person chooses something else.
  - **`next` after such a stop plays the next song,** whatever the reason is, since a person pressed
    it: here it does not only choose it. It is in `can` if there is a next one. The song that is
    left by it does not come into `skipped`.
  - **Two reasons at once:** this one goes before `no_output`, since no room can help. It stays
    until the music can be read or something else is played; then `no_output` shows, if it still
    holds. A `resume` is refused for the music first, and for the rooms after that.
  - **Somebody paused, and the drive goes only then:** the player has let go of the file after 5
    minutes, and nobody looks. It has no `reason` until somebody presses Play; that is refused with
    the word, and from then on the word is the `reason` too, for every client. `forMs` counts from
    when the player got this state with this `reason`. A refused `resume` changes `reason` and `can`
    in the same way if it finds something else than before, such as a changed file.
  - **Something new that somebody chooses** is looked at before the old sound ends: if its drive is
    lost, `play` and `playHere` are refused with the word, and what plays goes on. What Cassist can
    never play is `not_playable`, and so is every refusal of a source that section 11 takes from the
    older text and that has no code here, such as `unsupported_type`, `nothing_playable` or
    `unsupported_kernel`. That too leaves alone what plays.
  - **What nobody can notice,** said openly: a cut-off raw AAC, an MP3 that states no length, and an
    M4A that was cut off and can still be decoded. They end like a whole song.

    | `reason` | A client says | `resume` in `can` |
    | --- | --- | --- |
    | `library_gone` | "The drive or folder with the music is gone. Connect it, then press Play." | yes |
    | `library_changed` | "This song is not on the drive that is connected now." | yes |
    | `library_io` | "The drive does not answer." | yes |
    | `path_refused` | "Cassist cannot open the music folder any more. Choose it again in the settings." | yes |
    | `permission_denied` | "Cassist may not read this music. The rights of the folder or the file have to be changed on the computer Cassist runs on." | yes |
    | `file_damaged` | "This file is damaged." | no |
    | `file_changed` | "This file has changed. Play it again from the start." | no |
    | `file_missing` | "This file is gone." | no |

- A live input that stops sending is `waiting`. Its sound comes back by itself with the sender, once
  its clock is locked.
- **Temporary inputs** go when they have ended, 60 seconds after they failed (so that their client
  can read why), or when for 10 minutes nobody has started or heard them, except a `url` that waits
  for its device (section 2).
- **An `announcement`** is a file or URL that is always temporary; route it with `ifBusy: mix`.
  There is no speech from text in the engine. It has at most 20 MiB and 5 minutes of sound, 20
  seconds to begin, and counts as ended after 3 seconds without data from its sender; silence in it
  is no end. **It goes on if its client disconnects,** as a script does after its request.
- **`duck: {gain, downMs, upMs}`** at an announcement: everything else at the same outputs gets
  quieter by `gain` meanwhile, also if the announcement gets there through a bus. Announcements
  never make each other quieter.
  - **It is a level of its own.** `gain`, `mute`, `volume` and `revision` of the others never change
    because of it, so nobody has to put anything back. If somebody changes them meanwhile, that
    holds.
  - The announcement waits until the ramp is down, so that its first word is heard. 0 means the
    shortest ramp, 5 ms, never a jump. Nothing gets quieter while it is still fetched.
  - It ends with the announcement, however that ends: played, stopped, removed, failed, its route
    gone, or the pairing of its client removed.
  - Several at once: the quietest level counts, never the sum. The level comes back after the last.
  - It works for each output on its own: a room without the announcement stays as it is.
  - The announcement and the quieter music always fit together. On outputs with a long lead, such as
    Cast, both are heard a little later.

## 6. Clients and rights

- Each client is paired on its own: app, Home Assistant, web interface, each agent, each script.
  - `view`: all lists. **That includes the names of all devices and what plays in every room;**
    whoever pairs a client is told that.
  - `control`: created inputs, buses and groups (also those of others), routes, fades, transport,
    volume.
  - `setup`: `rename` of outputs and established inputs, `leadMs` of established inputs,
    `correctionMs`, everything in sections 12 and 13, and the hosts at home that a URL may name.
  - **`right` in the answers of `state` and `watch`** says which of the three this client has, so
    that it shows no button that would only be refused. `setup` includes `control`, and `control`
    includes `view`. If the owner changes it, the engine ends the connection, and `changes` answers
    `resync`; the client learns the new one when it begins again.
  - A pairing from before this API keeps what it has: reading becomes `view`, controlling becomes
    `control`. The release that brings this tells the owner what `view` now shows. None gets
    `setup`.
- **A URL** with `control`: only `http` and `https`, without a user name or a password
  (`credentials_in_address`).
  - **Allowed are the internet, and at home only the addresses that the setup names**
    (`host_not_allowed`). At home is every address that is not public, every address in a network
    that the engine itself is connected to, also a public one, and every special address of the IANA
    lists, also inside IPv6 forms such as NAT64. `::ffff:a.b.c.d` is the IPv4 address.
  - **Never allowed:** loopback, unspecified (`0.0.0.0/8` and `::`, which lead to the computer
    itself), broadcast, reserved, link-local, multicast, and Cassist itself, which means the
    addresses and ports on which its processes listen, not the whole computer. The same if such an
    address stands inside an IPv6 form.
  - The engine looks the name up once, checks **every** address it gets, leaves out those that are
    not allowed, and connects to exactly the address and port that it checked, without a second
    lookup in between. Only if none is left, it is `host_not_allowed`. The same for each redirect,
    at most 5, never from `https` to `http`, and for every address in a playlist. The engine sends
    no token there.
  - What fails after the answer becomes the `reason` of the input: `host_not_allowed` only if an
    address was the cause, otherwise `unreachable`, `timed_out`, `not_found`, `too_large` or
    `not_playable`. Where a refused redirect led is in `details`, as host and port, only for the
    client that made the input and with `setup`.
- **An `announcement` from the client's own computer** needs no setup: allowed, in addition to all
  of the above, is exactly the IP address from which this client is connected, with the port that
  the URL names.
  - It is the peer address of the socket that brings the request with the `source`, never taken from
    a header. The engine keeps it with the input: whoever sends `play` later, it is fetched only
    from there.
  - **If the client runs on the same computer as Cassist,** so that it is connected from loopback or
    from one of this computer's own addresses, every home address of this computer counts as its
    address. Loopback stays refused as a target, and so do the ports of Cassist.
  - For a client on another computer, a second address of that computer, also IPv6 in place of IPv4,
    is not allowed in this way. No redirect to another address, and no playlist.
  - Said openly: behind a proxy, a tunnel or NAT, all clients have the address of that computer.
- **The allowed addresses,** with `setup`: `addresses`, `allow_address`, `remove_address`.
  - An entry is a name or an IP address, and a port in a field of its own (`nas:8000` as a host is
    `not_an_address`); without one it counts for 80 with `http` and 443 with `https`. At most 64. It
    is good for every client with `control`. Compared are names without regard to capitals and
    without a final dot, and IP addresses in the form that the [URL
    standard](https://url.spec.whatwg.org/#host-parsing) makes of them.
  - **The permission belongs to what was typed.** The engine looks a name up at each fetch and
    connects only to the address that it has just checked, at home and never one of those above. So
    a name may lead somewhere else at home tomorrow. A redirect needs an entry of its own.
  - One that is there already: `changed: false` and its `id`. `not_an_address`,
    `address_never_allowed` and `address_not_needed` (an IP address in the internet) say why one is
    not taken. A name is taken even if it cannot be looked up now.
  - Removing one ends at once what plays from there, with the reason `host_not_allowed`;
    `interrupted` names those inputs, with `check: true` beforehand.
  - `refused` has the last 8 addresses that were refused, only in memory, and which client asked.
    **A client chooses those addresses itself, so nobody allows one without looking:** a program
    shows it as text and asks first. `log` shows the changes with their `id`, never the address.
- `outputs` at each pairing: `"all"` or a list. The field is there from the start, and always
  `"all"` for now.
- **`log`:** `{at, time, client, clientName, operation, changes: [{kind, id, from, to}]}`, newest
  first, about 500. Ids only. A `stop` or `pause` by room has one entry for each player and each
  route that it touched. With `view`.

**Browsers do not work today.** The engine refuses every request with `Origin` or `Cookie` on
purpose, and wants an `Authorization` header, which a browser cannot set for a WebSocket. A browser
also cannot check our pinned key. So the web interface needs its own way in, which must not weaken
the others:

1. **The engine serves the page itself,** from the same address as the API, over HTTPS. For the
   first set-up the engine makes a certificate itself, and the browser warns. What to do then stands
   where the owner gets the address, not on the page itself, because a false page could say the
   same. The page where the code is typed has one line: "Check that the address begins with
   https://". Beside every code for a browser stands the full address at which to enter it. No
   client mentions the lock or "Not secure": browsers show that for the real Cassist too, as long as
   its certificate is self-made. Afterwards a real one comes by ACME, with DNS-01 by default and
   Cloudflare first. **Port 80 only sends browsers on,** and never takes a code or a cookie: it
   answers `GET` and `HEAD` whose `Host` is one of our addresses with 307 to `https://`, the entry
   of our own list, and `/`. Path and query are dropped, with `Cache-Control: no-store`. Any other
   `Host` gets 400 without a link. Never 301 or 308, because browsers keep those.
2. **A code of its own kind.** `cassist-engine player pair --browser`, or `make_code` (section 12),
   gives 8 characters, as `XXXX-XXXX`, from 32 that are hard to confuse. Case, spaces and the dash
   do not matter. It lives 5 minutes and works once. Section 12 says when it ends before that.
   **Wrong tries do not end it,** or any device at home could block pairing; guessing is bounded: at
   most 32 tries a second, counted by itself for each of three groups: this computer, addresses
   where a paired device proved itself lately, and all others. So a guesser at home cannot use up
   the tries of the owner's known devices. Of these, one address has at most 4 a second. Tests hold
   both. **Said openly: somebody at home with many addresses can keep out a new device while he
   guesses, and after a restart also a known one.** A browser on the computer Cassist runs on has
   its own tries. One more gets `rate_limited`, also with the right code: the engine does not check
   whether it is right, and the page tries again by itself. **The same code and nonce are looked for
   before the tries are counted:** a browser whose answer was lost gets it within the 60 seconds of
   point 3, also if no try is left. **So a 429 says only that this try did nothing;** an earlier one
   with the same nonce may have worked. After a 429 or a 503 a page keeps code and nonce, and asks
   again with both. The rights belong to the code: `control`, or `view` with `--view-only`, or
   `setup` only if the owner asks for it with `--setup`. The very first set-up uses `--first-setup`:
   also `setup`, but only if the engine has never had a pairing, otherwise `not_first_setup` and no
   code. After a restore, `--after-restore` does the same, only while nobody has `setup`. Wrong,
   used and ended get the same answer. It is never in an address, a log or an error.
3. **`POST /v1/browser/pair` with `{code, name, retryNonce}`** (a name of at most 128 bytes) makes a
   session. The same code and nonce give the same session for 60 seconds, so a lost answer costs
   nothing; for that time the engine keeps the value in memory, and never gives it out again once
   that pairing was removed. The cookie: `__Host-cassist` with 256 random bits, `Secure`,
   `HttpOnly`, `SameSite=Strict`, `Path=/`, `Max-Age=7776000`, without `Domain`. Its value never
   comes from the browser and never changes during a session, except by a move (point 6). The engine
   keeps only its hash. It is **a paired client like any other:** the same list, the same rights,
   the same life, and removing it ends open connections at once. **A pairing ends after about 90
   days without use.** The engine counts the time that it runs, and at most 7 days of each time that
   it was off. It never goes by the date, so a wrong clock ends no pairing, and one can also last
   longer. Only the engine decides it: no client has a date of its own for it, and `pairings` says
   about how many days are left. A browser with a valid session that pairs again ends the old
   pairing in the same step. **If the new right is smaller, it is refused** with 409
   `right_would_shrink`, and the code stays usable: otherwise a code for the tablet, typed into the
   wrong window, could take `setup` away from the only browser that has it. Whoever wants that sends
   `leave` first, and uses a code that this browser did not make itself: such a code ends with it.
   No place for another device: `no_place`; a browser that pairs again needs no new one. Whoever has
   no `setup` to remove one does it at the computer Cassist runs on, with `cassist-engine player
   unpair`, or on the page for administrators in Home Assistant. If the disk is slow, 503 comes
   after about 3 seconds. The answer: `{paired: true, right}`.
   - **`POST /v1/browser/session`,** with `{}` or an empty body, says whether this browser is paired
     and with which right, and sets the cookie again. If the engine cannot tell, it answers 503,
     never `paired: false`. A browser that is paired, but has no access now for another reason than
     its end, such as `limit_unknown`, gets 503 with `no_access_now` and `Retry-After: 60`, here and
     for `watch`, `request` and `move`. It keeps its cookie. The answer has the usual form of
     section 9 and, only with this type, `noAccess` beside `error`: `{type, title, status, error,
     noAccess}`. The word is that of `pairings` in section
     12. A client with a token gets the form of the [v1
     API](../v1/README.md#errors-limits-and-cost), without `error`. **`session` never deletes a
     cookie, also not with `paired: false`,** and a page sends `leave` only after a tap. A pairing
     can come back: a removal that was never saved may be undone when the engine restarts. So a page
     that is not paired asks `session` again when it is opened or seen, at most once a minute. The
     page calls it when it is loaded, once a day while it stays open and has a stream, right after
     `arrive`, and after a `not_paired` or a stream that ended without a reason. So a page that
     stays open for months does not lose the cookie, and a paired tab that is seen again costs no
     further request.
   - **`POST /v1/browser/leave`** ends the own pairing and all its streams at once, then answers as
     `leave` does. **Only the answer with `saved: "saved"` deletes the cookie.** With `not_on_disk`
     and `still_saving` it stays: it opens nothing any more, but the engine knows by it who asks
     again, and saves again. Meanwhile `session` answers `{paired: false, leaving: true}` and does
     not delete it; so it does if somebody else removed this browser. Without a cookie, or with one
     that the engine does not know: `changed: false`, `saved`, and any cookie is deleted. `pair`
     replaces such a cookie, and `arrive` treats it as unknown. If the engine starts again before
     the removal is saved, the browser is paired again, and `session` says so.
4. **The cookie is accepted only under `/v1/browser/`.** Never at `/v1/app` or under `/v1/router/`.
   A request with both `Cookie` and `Authorization` is refused. **There is no WebSocket for
   browsers:** news comes as an answer that does not end, and everything else goes as ordinary
   requests (section 9). The way in for apps stays as strict as it is, and a test holds that.
5. **Where a request comes from** is checked in this order: `Host` is exactly one of our addresses
   that are valid now, with its port (the owner's name stays one also when its certificate has run
   out); `Origin` is exactly `https://` and that `Host`; then the cookie or the code. **A cookie
   counts only at the address for which it was given,** compared without the port, because a browser
   has one cookie for all ports of an address. **Everything under `/v1/browser/` needs `Origin`.**
   Missing, `null`, another port or doubled: 403, and nothing is done, also not to the code. The
   name of the cookie is compared exactly, and twice in one request is refused; cookies of others
   are ignored, with up to 16 KiB of headers. `OPTIONS` gets
   403. No CORS headers. The page and its files are the same for everybody and need nothing.
6. **A paired browser moves to another address of the same Cassist** without a new code, from the
   number to the owner's name, or back. Otherwise the owner would lose `setup` on the page as soon
   as he opens it at his own name.
   - After a tap, and never by itself, the page sends `POST /v1/browser/move` with `{to: "name" |
     "number"}`. **The engine chooses the address,** never the page: the name whose certificate is
     valid now, or `ownUrl`, with the port at which Cassist itself serves it; `move_not_possible`,
     if there is none, or if the browser is there already. The answer has `url`, `ticket` and
     `leftMs`.
   - The ticket: 256 random bits, one use, 5 minutes, only for this pairing and for exactly the
     `Host` of `url`. The engine keeps only its hash, in memory. A new one of the same browser ends
     the old one, and so does a restart. In every other case: `code_not_valid`. It never counts
     among the tries for codes.
   - The page opens `url` with the ticket after the `#`; browsers do not send that part. The page
     there first takes it out of the address with `history.replaceState`, keeps it in memory, and
     **sends nothing before the person has tapped "Go on here"**. The question shows no name,
     because a name could only come from the link: "You came from Cassist at another address. If
     somebody sent you this link, close this page."
   - `POST /v1/browser/arrive` with `{ticket}` gives this address a cookie with a new value, which
     is good only for `session`, and only until the ticket would have ended, though never during a
     save. **It ends at once if the pairing is removed, leaves or makes a new ticket,** so no
     `session` brings a removed browser back. **The first `session` with it completes the move:**
     value and address are saved, then the old value ends with its open connections. Same id, right
     and name. **So if anything is lost before that, the old address goes on working,** and a tap
     there begins anew. (A pairing with a smaller right that this browser had at the new address can
     be lost to it then.) If it cannot be saved: `not_saved`, and the old one goes on.
   - On a slow disk, `session` answers `saved: still_saving`. Until the save has ended, only the old
     value works; the page opens no stream yet, asks again after growing pauses, and keeps the link
     to the old address meanwhile. **`saved` left out means saved,** as in every ordinary answer.
     After a restart in between, what is on the disk counts.
   - If this browser has a pairing at the new address already: one with the same or a greater right
     stays, the ticket ends, and the answer is `moved: false`; one with a smaller right goes in the
     same save. `moved: false` sets no cookie. If `arrive` gets `code_not_valid`, the page asks
     `session` before it shows an error: a first tap may have worked.
   - The way back to the number belongs only to turning off or changing the name. Whoever controls
     the network there could take the pairing, as at the first pairing. So the page at the name
     shows `ownFingerprint` before it.
   - **A stolen session could be moved away from its owner,** who then has none, while the list
     still shows his entry. So every other device with `setup` gets the notice `browser_moved`, the
     entry in `pairings` has `movedAt`, and an old tab that still has a stream reads `moved`, not
     `removed`. Notice and `movedAt` are saved together with the move, one notice for each pairing;
     a device that gets `setup` later sees it too, and so does `cassist-engine player status`,
     because the browser that moved may have been the only one. A browser that is not paired says:
     "Was this browser paired before? Then somebody moved or removed it. If that was not you, look
     at the paired devices."
   - `log` says `moved`, never the ticket or the address.
7. **The page** is sent with `Content-Security-Policy: default-src 'none'; script-src 'self';
   style-src 'self'; img-src 'self'; font-src 'self'; connect-src 'self'; worker-src 'none';
   form-action 'none'; base-uri 'none'; frame-ancestors 'none'`, `X-Content-Type-Options: nosniff`
   and `Referrer-Policy: no-referrer`; it and everything under `/v1/browser/` with `Cache-Control:
   no-store`. It sends with `fetch`, never with a form. Names from outside are shown as text, never
   as HTML. No service worker. No HSTS, because that would take away the way past the warning.
   Artwork gets a path of its own later; it is not in this text.

**What stays weak, said openly:**

- **With the engine's own certificate, somebody who controls the home network can take the code at
  pairing, and the session at any later visit where the browser warns again;** Chrome warns again
  after a week. No code is needed for that. Safe are a browser on the computer itself, and the
  owner's own name with a real certificate. So the page offers that right after the first set-up. A
  browser moves there with one tap and keeps its right (point 6). Then a page with `setup` asks
  whether the browsers that were paired before should be removed: a stolen session ends only by
  that.
- **Every other HTTPS service at the same address, on any port, gets this cookie** when the browser
  opens it, and can replace it. With the Home Assistant app that includes Home Assistant itself, if
  it uses HTTPS. Its own requests to Cassist are refused, because their `Origin` is another port. A
  name used for Cassist alone prevents it.
- **Safari, also on iPhones:** expected to work, not tested. Firefox: to be tested with the built
  page.

The design had its security review, and so had the move (24 December 2026, by a model of the same
vendor); their changes are in this text. The stream had one of its own, by the same model; the most
important rule from it is the one about closing connections in section 9. The code needs a review of
its own.

**This way in is for browsers only.** The app and Home Assistant keep their pinned TLS and their
`Authorization` header as they are, and the engine never accepts a cookie there, nor their token
over plain HTTP. **Their pinned identity is a key of its own and must survive every change of the
browser certificate.** None of this is built or tried.

## 7. Errors

`{code, message, next, change, field, fields, id, current, retryAfterMs}`. Each operation lists its
codes under `errors` in operations.json. `change` is the place in the list, from 0. `message` and
`next` are **fixed sentences for each code**, in plain English: "This output already plays
something." and "Send ifBusy: replace to play this instead, or mix to add it." **Never a name,
title, address or secret in them:** those come from outside, and an AI could read them as an order.
`current` has the routes to it and its revision now, or in section 13 the whole line. `fields` is
explained there. `retryAfterMs` has a number for `rate_limited`, `unavailable` and `no_access_now`,
and is left out for all others. Our apps show their own words for a `code` that they know.

## 8. One source for all clients

- `api/router/operations.json` has each operation once: name, schemas, right, description. **From it
  will be made** the WebSocket messages, the HTTP paths with an OpenAPI 3.1 file, and the MCP tools,
  and a test will compare them.
- **MCP tools:** some AI providers are reported to refuse a tool whose schema has `allOf`, `anyOf`,
  `oneOf`, `not`, `if` or `dependentRequired` at the top. So these are left out there. The same
  rules are in the descriptions of the fields, and the engine always checks all of them.
- The patterns end with `(?![\s\S])`, the true end of the text. A language without look-ahead, such
  as Rust's `regex`, writes `\z`.
- Clients ignore unknown fields in answers. The engine refuses unknown fields in requests
  (`unknown_field`, with its name).
- Casting **from** the phone by Android's own Cast dialog ("Cast to ...") is not in this text. The
  app keeps a place for it, and the session that builds Google Cast owns that part.
- One header, `Cassist-Router: 1`, for everything except the paths under `/v1/browser/`, where page
  and engine come from the same version. An engine that does not send it back is too old: the client
  says that Cassist must be updated on the computer it runs on, and keeps the pairing.
- The app and Home Assistant use WebSocket only, as docs/ws-routing.md says. No fractions in
  numbers.

## 9. On the wire

**WebSocket.** The connection is that of the [app protocol](../app-wire/README.md), with the header
above. `messages` in operations.json has the form of each message, and the examples have each one.

- A request: `{type: "request", id, op, timeoutMs, body}`. `op` is `router.` and the name of the
  operation, such as `router.apply`. `timeoutMs` is at most 5,000, and that if it is left out (for
  `router.changes`: 5,000 more than its own `timeoutMs`); only `router.changes` may have 60,000.
- The answer: `{type: "result", id, body}`, or `{type: "error", id, error}`, with the error as in
  section 7. The app protocol has only a code there. A client that does not know the `code` takes it
  as a refusal without effect. **After `deadline_exceeded` or `unavailable` a change may still have
  been made:** ask.
- `watchEvent`, `watchAck`, `watchClose` and `watchEnd` as section 11 says. One watch for each
  connection, and one connection for each paired client. The engine keeps places for apps and Home
  Assistant that browsers cannot take.
- At most 4 requests are open at a time. One more place is only for `router.transport` with `action:
  "stop"`, by input or by output. **An `ask` for a `requestId` that is still open on the same
  connection takes none,** at most one at a time for each, otherwise `rate_limited`. A stop inside
  `apply` is an ordinary change. **One more place is only for `search`,** one at a time: it never
  waits before a volume or a `stop`, nor takes their place.
- **Over WebSocket, a request has at most 8 KiB, all of it; a longer one closes the connection**
  with 1009, so a client counts first. Over HTTP it gets `too_large`. The older limit of 4 KiB for
  the body does not hold here. With ids of 22 characters, 80 routes fit, and a group of 200 outputs;
  with longer ids, a client makes the group with some outputs and adds the others with `setGroup`.
- A message of the watch has at most 16 KiB, any other answer 64 KiB.
- An unknown operation gets `unsupported_operation`.
- **`browse`:** a client sends at most 16 in any second, one page after the other. Above 24, the
  engine answers `rate_limited`. Of all messages, a client sends at most 24 in any second, apart
  from a `stop`; more than 32 end the connection.
- **`sentMs`: how a command that was stuck is noticed.** Each command and each `watchAck` says how
  long after `hello` it was sent, by a clock of the client that only runs forward and also counts
  sleep (`elapsedRealtime` on Android, `CLOCK_BOOTTIME` on Linux). The engine compares that with its
  own time since it sent `hello`. No delay is the least difference seen on this connection,
  beginning with 0; each one seen counts 0.02 % of its age more, because two clocks never run alike,
  and none counts below 0 less that. What is up to 2 seconds above it is no delay either; what is
  more counts whole and is added to `ageMs`. A command without a `requestId`, such as a step of a
  slider, is then treated as if it had that `ageMs`. After `not_received` only the client's own
  `ageMs` is compared, without the delay. After four hours without a message only a delay of more
  than about 5 seconds is noticed, at worst 8; the next message that is not late makes it exact
  again. If `hello` itself was stuck, everything on this connection looks old. So a client that gets
  `not_received` or an unexpected `newer_command` for something that it has just sent opens its
  connection anew. Programs over HTTP have no greeting and leave it out.
- What this section does not name stays as in the app protocol: rising ids, `cancel`, text frames
  only, no compression, limits for the whole computer.

**Small messages.** [reader.py](reader.py) is the reference for all of this, and `sequences` in the
examples show messages in order and what a client then has. `repeats` there show lost answers and
repeated commands: `engine` what an engine answers and what then plays, `client` what a client sends
and says. Every client and every engine runs its part in its tests. `begins` for `engine`: one
player in the kitchen with an album of three tracks, `playing` or `paused` in the first, `playing`
the `third` from its beginning, `stopped`, or `slow`: stopped, and the next change takes 6 seconds.
That was a minute ago, except for `third`. A step with `timeoutMs` waits only so long, one with
`lateMs` was so much longer under way than usual, and the answer to one with `warns` has that
warning. In `client`, `then` is what the person does next in the same room: `step_up` has `from` and
`expect`, `volume` is an absolute value. Steps with the same time come over one connection, in this
order. What begins with `@` is filled in: the ids (`@other` is another room, free; `@all` a group of
both), `@track` the `trackInstance` then, and `@album` the same album again. In `then`, `sameTrack`
means the same `trackInstance`, and a place that did not go back; `rooms` are all rooms that the
player is routed to, and `volume` is that of the kitchen.

- **A whole entry** has `whole: true` in `watch` and `changes` and replaces what the client has:
  every new one, all in the first messages of a watch, and all after going on. `state` has only
  whole ones, without the mark. **A change** has the `id` and only the fields that changed, and is
  merged.
- **In a whole entry, a missing field has its usual value; in a change, it is as before.** A change
  always has the real value, such as `mute: false` or `can: []`, and null only where the value is
  null.
- Objects inside an entry come whole: `health`, `lead`, `fade`, `duck`, and in `player` each of
  `track`, `queue`, `modes`, `tags`, `preparing`, `skipped`, `sleep`. Only `player` itself is
  merged.
- **Usual values:** null, if a field can be null (but `channels` is 2, and null is sent); empty for
  lists; `media` `["audio"]`; `available` true; everything else that is true or false: false;
  `gain`, `correctionMs`, `positionMs` and `sampleAgeMs` 0.
- **What warns is never left out of a whole entry:** `health.state`, also `ok` and `unknown`, and
  every `state`, `sync` and `reason` that is not null. A client that finds a field missing shows
  nothing about it, never "all is well".
- Ages count from the message that brought them, each for itself: a new name does not make an old
  age new. `forMs` belongs to `state` and `reason`, `syncInSeconds` to `sync`: if one of these comes
  without its age, the age is null. So are `waitsFor` and `startsInMs`, if `state` comes without
  them. A client counts with a clock that also runs while its device sleeps. When `state` changes
  between playing and any other, `track` is sent too, so that every client shows the same place in a
  paused book. A jump is sent even if the entry otherwise looks as before.
- **Every message has `from`,** the `at` of the message before it on this watch, and fits only if
  the client stands exactly there. Without `from` are only an answer of `watch` that sends
  everything, an answer of `changes` without news, and `resync`. An answer with `resumed` has the
  `at` of the request. If a message does not fit, or its `sequence` is not the next one, or a change
  is for an unknown `id`, or a whole input or output has no `health.state`, the client begins again,
  at most once in 5 seconds. Until the new answer is whole it takes nothing more. For up to 5
  seconds it may go on showing what it had, if it says after 1 second that it is checking; then it
  shows it as old. With another `engineInstance` the old goes at once. Commands go on working with
  the same `engineInstance`, because the engine decides.
- **A split message:** all parts have the new `at`, and all but the last have `more`. So from the
  second part on, `from` is that same `at`.
- **With `lists`, only these lists count:** `at` moves when something in them or the setup changes,
  and a first answer has the `at` of the last such change.
- **What follows from a change is sent with it:** the `revision` of an output or bus, the `volume`
  and `together` of a group. An `id` that exists now is never in `removed`, also if it was gone
  meanwhile.
- **A slow client gets no queue.** The engine keeps one number for each client: where it stands.
  What changed meanwhile comes whole. An entry that changes before a client ever got it comes whole
  later.
- **Acknowledging costs more than its 32 bytes:** a packet and a wake-up on both sides. So
  `watchAck` with a `sequence` confirms everything up to it. The engine sends on while at most 8
  messages and 64 KiB are not confirmed; then it keeps only the number. In the middle of a split
  message it waits for the confirmation and then sends the rest: the number counts only once the
  last part was sent. A client confirms at once after 4 messages, otherwise at the latest 1 second
  after the first that is not confirmed; or with any request, which can carry `seen`, the last
  `sequence` that it has read. The 10 seconds begin with the oldest message that is not confirmed.
- **Ids are short.** The engine gives the things that it makes a letter and a stored counter, such
  as `r1k`, never used a second time. The counter is stored in steps of 1,000 ahead, so that a new
  route or announcement writes nothing to the disk; after a crash some numbers are skipped. After a
  restore from a backup the counter jumps far ahead, so that an old id never means another thing.
  `at` has at most 12 characters, and is different for each start of the engine and each choice of
  `lists`. For one that it did not make for these, `changes` answers `resync`, and `watch` sends
  everything. An id is no secret and gives no right. For a client, both stay
  opaque.
- Everybody gets the same events, also the client that made the change. Answers and events of one
  connection come in the order in which the engine applied the changes. What comes before the answer
  to a new `watch` belongs to the old one, what comes after it to the new one. Between `watch` and
  its answer, a client takes and confirms nothing: the numbers begin again.
- **An error leaves out what is null,** as everything else. It keeps `message` and `next` for
  programs and agents: errors are rare.
- Empty lists in `changed` and `removed`, an empty `removed`, and `setupAt` that did not change are
  not sent.
- **Open:** compression or a binary form. They are not allowed today, and would cost memory for each
  client. Bytes, memory and CPU are to be measured once an engine speaks this API. A client could
  then offer it in the upgrade; an engine that does not know it answers without it.

**Browsers.** `browser` in operations.json has the form of each request under `/v1/browser/`; all of
them are `POST`. Errors come as over HTTP below. The engine asks for no `Content-Type`; `Origin`
keeps others out, and is checked before anything is read from the cookie or counted.

- **`watch` gives an answer that does not end** (`application/x-ndjson`): one JSON message in each
  line, the first one at once. The first is `watch`, then come `watchEvent`, `alive` and `watchEnd`,
  with the same `from`, `at` and `more` as over WebSocket. There is no `sequence`, no `watchAck` and
  no `seen`: if the engine cannot write, it keeps only the number where this client stands, and goes
  on when it can. A line and a split message that it has begun it always finishes. Only `watch` and
  `watchEvent` go into the reader of reader.py.
- **`alive`** comes if the engine sent nothing else for `aliveSeconds`, which is 15 for now. If
  nothing at all came for twice that time and 5 seconds, the page counts the stream as dead, and
  ends that request too, or the browser keeps the connection.
- **`change` puts answers and news in order,** as they come on two connections. Each line has the
  number up to which everything is in it, and the answer to a `request` that changed something has
  the number of that change; one with `repeated: true` has the number of now, because the engine
  does not keep the old one. A page holds its slider, or "now playing", until its stream has reached
  that number, and lets go at once if the answer has none. An entry that was changed and changed
  back is sent all the same, so the number is always reached. If a change brings no other news to a
  stream, the engine sends a line with only `change`, where `from` and `at` are the same. Without a
  living stream a page does not wait, and never longer than 5 seconds. When a stream begins anew,
  all waiting ends: the page takes everything from the state, never from the old answer.
- **At most 4 streams for each paired browser.** One more gets `too_many_windows`, at once and as an
  ordinary answer (`no_capacity`, if all browsers together have too many); an `at` that came with it
  stays good. With `takeOver: true` the stream that began first ends with `taken_over`. **A page
  that reads `taken_over` never begins again by itself,** also not when it is seen again, or two
  tabs would throw each other out for ever. It sends `takeOver` only right after a tap. Browsers
  open 6 connections to one address. So a page has at most one request on its way besides a `stop`
  and a `search`; then a `stop` nearly always gets out at once, also from another tab.
- **A tab has one stream.** A new one with the same `tab` replaces the old one, which ends with
  `replaced`, and only then the engine counts. If the stream that the page uses now ends with
  `replaced`, because an old request came late, it begins again with the usual pauses. A page does
  not store its `tab`: a copied tab would have the same one.
- A hidden tab closes its stream after 30 seconds, and goes on with `at` when it is seen. After a
  break of the network of more than about 15 seconds the stream has ended too; the engine notices it
  after about 30.
- **A connection stays open only after a request that passed everything:** `Host`, `Origin` where it
  is needed, a valid cookie, and a body that was read to its end. After every other answer the
  engine closes it, with `Connection: close`: every refusal of those checks, every request without a
  valid pairing, also `pair`, `arrive` and the files of the page, and every malformed one.
  **Otherwise the body of a refused request could be read as the next one, with a forged `Origin`
  and the cookie of the owner** (tried in Chromium against a small server). An operation that is
  refused, such as `output_busy`, closes nothing.
- Each request on a connection is checked anew, as if it were the first. The length comes only from
  one `Content-Length`; `Transfer-Encoding`, a doubled length, a `GET` with a body, and bytes after
  the end of a body are refused and close it. Head and body together have 5 seconds. After `watch`
  the connection is never used again. **Right and pairing are checked again in the step that makes
  the change,** so a request that was under way does nothing after a removal.
- **A request:** `{op, body}`, one operation, at most 8 KiB. `router.watch`, `router.changes` and
  `router.leave` are not among them: the stream and `/v1/browser/leave` take their place. **It says
  `stream` and `sentMs`,** as over WebSocket: `stream` stands in the first line of each stream, and
  the time counts from that line. Without a living stream it leaves both out. **A command that names
  a stream which has ended, which the engine does not know or which is another browser's counts as
  older than 10 seconds:** what makes it quieter is done, anything else gets `not_received`. Then
  the page begins its stream anew and may repeat once, within the 10 seconds, with a greater
  `ageMs`. Requests that only read are answered as usual. In some browsers the running clock stands
  still while the computer sleeps. So a page that sees its running clock and the time of day drift
  apart by more than 2 seconds begins its stream anew before it sends; a `stop` goes at once,
  without both. **A `stop` that names no stream ends every stream of this browser, before it is
  carried out,** with `resync_required`: so every `play` that this browser sent before and that the
  Stop has overtaken counts as too old, and starts nothing after it. **For 10 seconds after EVERY
  Stop of a browser, with or without a stream, its commands that name no stream count as too old
  too:** the engine cannot see which of the two was sent first. What makes it quieter is done,
  anything else gets `not_received`; `check` is not concerned. The page then begins its stream at
  once, without the usual pause, and sends such a command again only if the person pressed neither
  Stop nor Pause after it. **Section 3 says which older ones it may send again; all that is allowed
  here holds only within that.** An `apply` with a `stop` counts like a Stop, and so does every
  `pause`, also in ending the streams. All of this does not hold for a Stop that was refused, for
  one that was carried out before, for one with `ask` or `check`, and for one with an old
  `engineInstance`. Each tab then begins its stream anew. **A page sends a `requestId` with every
  `apply`, `transport` and `output`,** because a browser may send a `POST` a second time by itself
  if a kept connection breaks. Only the steps of a slider go without: they are always absolute
  values, never "5 more", so a repeated one does no harm. **The limits are those of WebSocket,
  counted for each paired browser, all its tabs together:** 4 open requests, one more place for a
  `stop` and one for a `search`, 16 `browse` and 24 requests in any second; a `stop` is free of the
  last. More gets `rate_limited`. The engine works on one for at most 5 seconds, then it answers
  `deadline_exceeded`; a page waits 8 before it says that nothing came. A slider has at most one
  step on its way. A connection for requests rests at least 60 seconds before the engine closes it.
- **Removal, `leave` and a completed move end all streams of that pairing at once,** with `watchEnd`
  and `removed` or `moved`; a changed right ends them with `right_changed`. The line can get lost,
  so a page asks `session` whenever a stream ended without one that it knows, before it begins
  again.
- **A browser that is not paired any more** gets 401 `not_paired` to `watch`, `move` and `request`.
  `forbidden` means only that a right is missing, or a wrong `Origin`.

**When a connection fails,** for all clients alike:

- One that ends before the TLS handshake is complete means "try again", never "wrong certificate" or
  "another Cassist". A flooded engine closes some at that point and cannot say why. Only a complete
  handshake with another key says that it is another one.
- A client comes back by itself with the pauses of
  [Reconnection](../app-wire/local-player.md#reconnection): 2, 4, 8, 16, 32, then 60 seconds, each
  with up to half of it added by chance, one attempt at a time. `Retry-After` and `retryAfterMs`
  count at least. This is for a connection that failed. On one that works, a watch that ended with
  `resync_required` begins again after the pauses of section 3 (1, 2, 4 up to 30 seconds), and one
  whose message did not fit at once, but at most once in 5 seconds.
- After TLS, a limit is always named: `rate_limited`, `too_many_windows`, `no_capacity`, `no_place`.
  Never as a wrong code or as `not_found`.

**HTTP.** The paths are in operations.json, for programs and agents with a token in `Authorization`.
A `GET` has its fields in the query, a `POST` has JSON of at most 8 KiB. An error is
`application/problem+json` ([RFC 9457](https://www.rfc-editor.org/rfc/rfc9457)): `{type, title,
status, error}`, with `type` `/problems/` and the code, `title` the message, `status` from
operations.json, and `error` that of section 7. 401 is as in v1, except `not_paired`, which has the
form of the other errors; 429 and 503 also have `Retry-After`.

## 10. How an output joins a live input

Not built and not tested. Numbers with a star are proposals, not measurements.

1. **Glide:** the outputs that play change their speed by at most 0.09 %. 0.01 % stays free for the
   clocks. One second of extra lead takes about 19 minutes.
2. **Silent moments:** in a real pause, the missing time is added at once, in all outputs of the
   input together. A pause is real if every channel stays below -70 dBFS* (peak) for at least 500
   ms* without a break.
   - The time is added as soon as the pause has lasted that long. Where it ends, a live input cannot
     tell beforehand; the added silence only makes it longer.
   - Only the input's own sound counts, before volume and mixing. A paused or lost input is a pause
     too.
   - Quiet music is mostly above this level; noisy inputs may never fall below it. Then only the
     glide works. That is the safe side.
3. **The new output is silent** until it is in sync, and shows the time left.
4. **The engine learns:** it keeps, for each kind of output, the largest lead that was needed. A
   live input that is routed to such an output gets that lead from the start. A lead that the owner
   set always wins, for example a short one for a microphone. The learned lead is shown, so that
   nobody wonders about the delay.
5. **Never by itself:** a gap in outputs that play. It comes only if somebody asks for exactly that.

Later, not now: a blind listening test of the glide and of the added silence.

## 11. What still comes from the older player texts

These rules hold for the router, by name, until they are moved here. They stay readable until then.
Where they and this text differ, this text counts.

| What | Where |
| --- | --- |
| Fields of `track`, `queue`, `skipped`; the position and how a client works it out; when `trackInstance` rises; what a jump is | [local-player.md](../app-wire/local-player.md), the state of the player and its events |
| `modes`: order, repeat, the end of a folder | [player-modes.md](../app-wire/player-modes.md) |
| `preparing`: `copying`, `held`, `ready`, `failed`, and when something starts by itself (`finding`: section 3) | [player-preparing.md](../app-wire/player-preparing.md) |
| `tags` | [player-tags.md](../app-wire/player-tags.md) |
| `browse`: order, `truncated`, how long an `id` lives, how many requests | [Browse](../app-wire/local-player.md#browse) |
| Where a folder begins, and which file is refused with what; for `seek`, `not_active` is checked before `stale_track` | [Commands](../app-wire/local-player.md#commands) |
| Storage that is slow or hangs never holds up a `stop` | [Slow or hung storage](../app-wire/local-player.md#slow-or-hung-storage) |
| Watch: always the newest state, a gap in the sequence, limits for a client (how it is confirmed: section 9) | local-player.md and [session-watch.md](../app-wire/session-watch.md) |
| Keepalive; reconnecting, `401`, `429`, `503`, a new `engineInstance` | [Connections](../app-wire/local-player.md#connections-and-vanished-clients), [Reconnection](../app-wire/local-player.md#reconnection) |
| What the owner is told, and no titles in the engine's own logs | local-player.md, the introduction |

**Every exception that the [app protocol](../app-wire/README.md), the session watch, the
[v1 API](../v1/README.md) and the [LAN service](../../engine/lan-service.md) make for
`Cassist-Local-Player: 1` holds for `Cassist-Router: 1` too:** for reconnecting, for a new
`engineInstance`, for keepalive and for the answer to a cancelled request. Where these texts say
*player watch*, read `router.watch`; for `localplayer.command`, read `router.apply`,
`router.transport` and `router.output`. Only the block after an unknown outcome does not hold:
`requestId` takes its place.

## 12. Setting up Cassist itself

All of this needs the right `setup`, except `leave` and one kind of notice, and `agents` is false
for it in operations.json: **no tool for an AI agent is ever made from it.** A client learns by
`setupAt` that something changed, and reads it again. `setupMissing` and `webAddress` come with
`setupAt`: a `setupAt` without them means false and none. Not built yet.

**Secrets** (tokens, the secret of a customer) go only into Cassist. They are never in an answer, an
error or the `log`; `secrets` names only which are set. The engine decides by `secret` in
`providers`, and treats a field that it does not know as a secret. `log` has the client, its name
and the `id`, never the name, the address or the network of what was changed. These operations have
no `requestId`: after a lost answer, a client reads what is there now.

**Texts from outside,** such as the names of devices and DNS records or the links of an authority,
are only text to show. A page makes a link only of a `terms` or `url` that begins with `https://`.

**Paired devices:** `pairings`, `remove_pairing`, `leave`.

- `id` is a random value, stable over a restart and a restore. `number` is the one that
  `cassist-engine player paired` shows. It is only to show, never to remove by: after a restore it
  can belong to another device.
- **`endsAfterDays`: about so many days without use are left,** rounded down, and 0 is less than
  one. A client says "Ends in about 71 days if it is not used." It computes no date from it, and for
  a device that is used it stays near 90: each use sets it back, whatever a clock says. So whoever
  wants to know whether a device is still used looks here, not at `lastUsed`. After a power cut it
  can lack about a week of uses.
- `pairedAt` and `lastUsed` are dates only to show, as far as known: they are wrong if the clock of
  that computer was wrong then, and null if it was not set. `lastUsed` is the last use for which the
  engine trusted the clock, so it can be older than the real one, and null or left out also for a
  device that was used. A client never says by it that a device is not used. Nothing is decided by
  them.
- `claims` is what the device said it is when it paired: `app`, `home_assistant`, `browser`,
  `agent`, `script`, `other`. A display says "says it is ...". `POST /v1/pairing` takes `claims` and
  a `name` of at most 128 bytes, both optional. **Everybody with `view` sees that name,** in the
  `log` and as `createdBy`; a client says so beside the field.
- Removing works at once, and open connections end. **A removal that is not on the disk yet stays in
  the list,** with its `saved`, until it is. Such a device has no access any more. Sent again, by
  one with `setup`, it saves again. An `id` that is gone is `changed: false`.
- **`remove_pairing` never removes the device that asks** (`this_device`), so a forgotten or wrong
  field cannot do it. `leave` ends the own access, with any right. A lost connection proves nothing;
  a refusal afterwards does.
- **`noAccess`:** a device is paired and has no access now. `limit_unknown`: "This version of
  Cassist does not know what this device may use. It has no access." That happens if an older
  version runs again after a failed update; the device keeps its pairing and hears 503.
  An open word: for one that it does not know, a client says "This device has no access now."
  Such a device can be removed like any other.
- `setups` counts the devices with `setup` that really have access. **A browser is paired at one
  address of Cassist.** If that name goes, or the computer gets another IP address, the browser must
  be paired again, unless it moved before; apps need not. The engine keeps for each browser which
  address it was; if that has been gone for 30 seconds, the entry has `addressGone` until it is
  back, and does not count here or for `setupMissing`. The last one can be removed or leave too; a
  client sees it from there and asks first.
- `addedBy` is the device whose code was used. If that one is removed, a client asks: "Synthetic
  phone added 2 devices. Remove them too?" It never does that by itself.
- **`setupMissing` is true while no device has `setup`,** for every client: after a restore, after
  the last one was removed or ran out, or after an update from an older store. The way back is a
  code from the computer Cassist runs on, with `cassist-engine player pair --browser --setup`, or
  from the page for administrators in Home Assistant. Right after a restore the installation itself
  uses `--after-restore`, which works only until the restore is settled.

**One-time codes for other devices:** `make_code`, `cancel_code`.

- With `control` or `view`, **never with `setup`:** that is given only at the computer Cassist runs
  on, or on the page for administrators in Home Assistant. A code works once and lives 5 minutes. It
  ends with its maker: when that device is removed or loses `setup`.
- **Only one code waits at a time.** A new one of the same device ends its own old one. If a code of
  somebody else waits: `code_waiting`. A code from the computer itself or from Home Assistant is
  always given, and ends the one of a device, so that a stolen device cannot block the owner.
- No code waits for the clock of the computer Cassist runs on: it lives 5 minutes by the time that
  the engine runs.
- The code is in this one answer only, with `Cache-Control: no-store`, never in the `log`. A lost
  answer is not repeated: make another. A page shows the long code only after a click, as text and
  as a QR code that holds just this text, and takes it away when it was used, cancelled or has
  ended. It counts `leftMs` down itself.
- `setupAt` changes when a code was used, cancelled, replaced, or ended with its maker, not when its
  time is up. Used means: `pairings` has a new entry with the own `id` as `addedBy`.
- **A long code names an IP address, never a name:** there the client could meet the certificate of
  the page, which has another key. It is the engine's own address to which the device that asks is
  connected, if that is in `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16` or `fc00::/7`; otherwise
  a private IPv4 address of the engine, then one in `fc00::/7`; without any: `no_private_address`.
  The port is the one for apps. With two networks at home, the new device may not reach it, so a
  page shows `address` too.

**What the owner should know:** `notices`, `confirm_notice`. **The first release has no backup and
no restore, so `restored` and `--after-restore` do not occur in it.** `kind` is an open word: a
client shows a notice that it does not know with a general text, and never fails on one, so that a
later engine breaks no older app.

- `restored`: Cassist was restored from a backup, so removed devices may have access again. Devices
  keep `view` and `control`, but nobody has `setup` until somebody uses a code made with
  `--after-restore`. While the engine cannot write to its disk that this is settled, no code gives
  `setup`, and the command says why. **A disk or folder that was copied back as a whole is not
  noticed as a restore.**
- `setup_code_made`: at the computer or in Home Assistant, a code with `setup` was made.
- `browser_moved`: a paired browser moved to another address of Cassist (section 6), with its
  `pairing`. Whoever did not do that himself removes it. The browser that moved does not get it. It
  stays until it is confirmed.
- `flooded`: somebody opens so many connections that others were closed or refused, because places
  or the rate were used up. An address that only pushes out its own silent ones does not count.
  `address` is the one that holds the most places. It is null if they come from many, or from this
  computer itself, as those behind a proxy do. **It can be forged,** and a client says so. It goes
  by itself 10 minutes after the last refused connection and after a restart. `setupAt` changes only
  when it begins and ends. No address stands in `health`, `state` or `log`.
- `home_network_unknown`, `no_home_network`, `network_card_unclear`: Cassist listens on all
  addresses, but lets devices in only where it knows that they are at home. The first: it cannot
  tell what the home network is, and only the computer that it runs on gets in. The second: it has
  read its network cards, and none of them is at home, for example in a container or on a rented
  server; again only the computer itself gets in. The third: it cannot tell whether everybody on
  some network cards is at home, and refuses connections over them. That can also shut out devices
  on another card in the same network. The usual rules for networks at home hold everywhere all the
  same. At most one of the three at a time, in this order.
  - `cards` is always there with these three kinds: the names of such cards, 0 to 64 plain texts
    from the system, such as `eth1`. It is only to show, as text; who gets in never depends on it,
    and it need not name them all. If the list is empty, a client names none.
  - `saw`, only with `no_home_network`: what the cards are instead, 0 to 8 open words, each once:
    `virtual`, `tunnel`, `mobile`, `public_address`. A client leaves out a word that it does not
    know.
  - It comes and goes by itself, but can stay for as long as such a card is there. `setupAt` changes
    then, and when `cards` or `saw` changes. Nobody confirms it: `confirm_notice` answers `changed:
    false`, and it stays.
  - With the first two, a device on another computer loses its connection after 30 seconds.
    So mostly only a browser on the computer itself sees this notice.
- `update_went_back`: an update did not work, and Cassist went back `to` the version before by
  itself. `from` is the one that failed. `cause`: `crashed`, `not_ready` or `restarts` ("Cassist
  restarted too often after the update"). It is an open word; for one that it does not know, a
  client names no cause.
  - **`control` is enough for this kind:** to see it in `notices` and to confirm it. It is on a
    fixed list of the engine. Every other kind needs `setup`, also a new one that nobody has thought
    about: with `control` it is not shown, and `confirm_notice` for its `id` is `not_found`, word
    for word as for an `id` that does not exist.
  - It comes only with a restart of the engine. So a client with `control` asks for `notices` once
    after each new `engineInstance`, and never otherwise.
  - The same way back keeps its `id` and its confirmations over restarts. A later version does not
    have it.
- The `id` is new for each notice and never comes from a backup; a confirmation counts only for the
  device that sends it.

**Networks that count as home:** `networks`, `add_network`, `remove_network`.

- Cassist closes a connection from any other network before TLS, without a word. Being at home
  allows only to connect: every request still needs its pairing.

    | A connection comes from | At home? |
    | --- | --- |
    | This computer itself | Always |
    | Private IPv4 or `fc00::/7`, in a network to which a real network card is connected directly | Yes (`own`) |
    | A link-local address, on the card that it names | Yes |
    | Public IPv6 | Only in a directly connected prefix of 64 bits or longer, if it called an address of the same card, and that card also has a private address |
    | A VPN, a mobile connection, a container bridge, a network behind a router | Only if the owner added that network |
    | Public IPv4 | Never |

- If the engine cannot read its networks, only this computer itself counts.
- **Only private networks can be added:** inside `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16` and
  `fc00::/7`, and of `100.64.0.0/10` a part of `/16` to `/32`, with the warning
  `provider_addresses`. Everything else is `network_never_allowed`. `check: true` gives the warning
  and the stored `range` before the tap, and changes nothing.
- If one added network lies inside another, they become one, with a new `id`; the old ones are
  `not_found` then. Neighbours stay two. An added one that is covered already is `changed: false`,
  with the `id` of the one that covers it. `own` networks take no part in this: one that the
  computer has itself can be added too, and stays when the computer moves.
- There is no fixed number: the stored list has at most 16 KiB, then `no_capacity`. `networks`
  answers in pages, as `state` does.
- **Removing one ends at once the connections that no other network covers.** `check: true` says
  beforehand how many, and with `isYou` whether this client is one of them. If the network of the
  computer itself changes, connections end only after 30 seconds without it.
- `refused` counts by network, never by address, for a day: "Devices from 10.20.0.0/24 were refused.
  Is that one of your networks?"

**The certificate for the web page:** `certificate`, `set_certificate`, `try_certificate`,
`remove_certificate`, `dismiss_record`.

- `set_certificate` replaces all settings and begins; whether it works is seen in `certificate`:
  `state`, `step` and `problem`. `renewal_failed` means that the certificate still works.
- **A secret that is left out stays only if `name`, `directory`, `provider` and all its other fields
  are unchanged;** otherwise `field_missing`. So nobody can have a stored token sent to another
  place. For `customer`, `{id}` without `secret` keeps the secret only with the same `directory` and
  `id`; without `customer`, there is none any more. `root` counts only for the connection to
  `directory`, never for the DNS provider.
- All `settings` together have at most 4 KiB, and the whole request 8 KiB as any other: a client
  counts first. The engine takes each address apart with a real parser; the pattern is only a first
  sieve.
- **The name can go away under the page itself.** Its cookie belongs to that name, so a browser that
  has the page open there must move to `ownUrl` before (section 6) or be paired again there. With
  `check: true`, `set_certificate` and `remove_certificate` say it beforehand with `endsYourAddress`
  and `browsers`, and change nothing. That needs no secret and no `agreeTerms`, so a token is sent
  only once. A page asks that first, and shows `ownUrl` as a link before the tap, because the answer
  may not arrive.
- `agreeTerms` is the own click of the owner and is never set beforehand.
- `address` is what would be written into the DNS, only a private one. `conflict` is a record of
  somebody else, which Cassist does not touch. `leftBehind` are own records that only the owner can
  delete now.
- The pinned key of the apps is another one and never changes with this.
- **`webAddress` in `state`,** for every client, is the page at the owner's name while its
  certificate is valid. The name may not work in every network at home, so a client offers it beside
  the address with the number, never alone.

## 13. Setting up speakers, streams and music folders

As in section 12: all of it needs `setup`, no tool for an AI agent is ever made from it, there is no
`requestId`, and news comes through `setupAt`. The `log` has only the `id`. Not built yet.

**A *line* is an established input or output:** something outside Cassist that sound comes from or
goes to, such as a speaker, an AES67 stream or a VBAN receiver. Players, mixes and groups are no
lines; `apply` makes those.

| Operation | Does |
| --- | --- |
| `line_kinds` | What this engine can set up, with the fields of each kind |
| `lines` | What is set up, with its settings |
| `offers`, `leave_offer` | What was found in the network, and what the owner does not want of it |
| `add_line`, `change_line`, `remove_line` | One line each |
| `folders`, `look_in_folder`, `add_folder`, `change_folder`, `remove_folder` | Music folders |

**`check: true` is no promise.** It changes and opens nothing, and names the errors that can be
known that way, and with `interrupts` what would fall silent. That a port is taken or a device is
away shows only once the line is open, in its `problem`. With it, `in_use` is no error; that
settings or secrets cannot be kept now is one. A page may send it when somebody leaves a field,
never at each key.

**The kinds describe themselves,** so a new kind needs no new app. Each has a `direction`, a `group`
(`home` or `studio`) and `fields`:

| Of a field | Meaning |
| --- | --- |
| `type` | One of seven: `text`, `long_text`, `number`, `yes_no`, `choice`, `address`, `secret`. A client that meets another cannot offer this kind, and says so |
| `label`, `help` | English, from the engine. A client shows its own words for a `kind` and `key` that it knows. `help` is always shown before the tap |
| `required`, `advanced` | `advanced` stands behind "More settings" |
| `default` | The value that counts if the field is left out |
| `min`, `max`, `unit`, `maxBytes`, `choices` | Limits. A network card or a clock is a `choice` that the engine fills in |
| `note` at a choice or at a word of `special` | Shown beside it, before it is taken, never only in a help page: "Not proven. In long tests, packets of this length were lost." It can be taken all the same. English, from the engine: a client without words of its own for it shows it as it is |
| `form`, `example` | Of an address: `ip`, `ip_port` or `url` |
| `special` | At a number, an address or a text: words in its place, such as `as_sender`, `any` for "any sender" or `direct` for "sent to us directly". **No number has a secret meaning,** such as 0 for "as the sender", and `null` is never such a word: it means the default |
| `onlyIf` | The field exists only if a choice has one of these values. One level only |
| `warnings` | To be read before this field is turned on |
| `make` | Of a secret: the engine can make a good one |
| `keepsSecret` | A change of this field leaves the stored secrets |

- `warnings` at a kind are to be read before "Add": `not_encrypted`, `no_password`,
  `controls_engine`. For one that it does not know, a client says: "Read Cassist's guide first."
- `available: false` is shown with its `message`, but cannot be added now (`kind_unavailable`).
  `typed: false` cannot be typed in, only taken from `offers`.

**Found devices are offered, not typed:** `offers`.

- **An offer is no input or output.** It is in no list of `state`, is not kept, and nothing is sent
  to it. So nobody in the network can put names among the rooms. `name` and `detail` come from
  outside and are only text. At most 200.
- `look: true` searches actively for 30 seconds. Only then is a new or lost offer news, at most once
  a second. Nobody asks again and again.
- `line` is there if it is set up already. `sameAs` is the offer of the same device found in another
  way.
- `add_line {offer}` takes address and format as they are now, and `settings` changes single fields.
  An offer that is gone is `not_found`. **If its address, port, path or protocol changes, it is a
  new offer with a new id:** so a password that somebody has just typed for one address never goes
  to another. **A device that goes and comes back keeps its line,** also with another address, if
  its kind has an id of the device.
- **Several speakers are several `add_line`, one after the other,** not all or none: one that fails
  holds up no other. A client adds only what stood on the screen as chosen at the tap, never what
  was found meanwhile.
- `leave_offer` with `left: true`: the owner does not want this one, such as a speaker of the
  neighbours. A client shows it apart, and it can still be added. A device without an id cannot be
  left out for good: `unsupported`. `offersWaiting` does not count it, nor its twin (`sameAs`).

**Lines.** The `id` is that of the input or output in `state`. How it goes now stands there, not
here.

- **All or nothing:** the engine checks the new settings as a whole before it changes anything. A
  key that is left out stays as it is; `null` means the default and, for a secret, "none".
- **`settings` has only what somebody chose.** What nobody chose is left out, also an ordinary
  default, and is never `null`. What somebody chose stays there also if it is the same as the
  default, such as `false` or 0, until `null` takes it back. What the engine picked for it stands in
  `show`, as text: "48 kHz (as the programme)". So a client that reads the settings and sends them
  back changes nothing, and what the engine picks can still follow a new name or a new description.
  A client shows a missing key as "Automatic" or with its default, and below it what is in force; it
  sends only what the person changed, and with a secret what the rule below wants.
- **Any older `revision` is refused** with `stale` and the whole line in `current`. A client keeps
  what the person has typed, marks what somebody else changed ("Changed meanwhile: name"), and one
  press saves the rest, never by itself. It then sends only the fields that this person changed, and
  with a secret what the rule below wants, with the `revision` from `current`; otherwise it would
  undo the other change. If both changed the same field, it shows the other value beside it before
  the press. **If anything without `keepsSecret` changed meanwhile, such as the address, the client
  throws a typed secret away** and asks for it anew beside the new value. Otherwise it would go to a
  computer for which nobody typed it.
- **Switched off** (`enabled: false`): its sockets are closed; settings, name and routes stay. In
  `state` it is `available: false`, or for an input `waiting`, with `switched_off`. **That is no
  fault,** and no client says "Check power and Wi-Fi". Switched on again, it goes on as after a
  restart of the engine.
- **While it sounds,** new settings, switching off and removing are `in_use` without `ifBusy:
  "replace"`. A new name is always possible.
- An `id` that was removed never comes back for another thing.
- **The same twice** (the same found device, also if it was found in another way, or the same kind,
  direction and settings) is `already_there` with its `id`, so an answer that was lost adds nothing
  twice. Secrets are not compared. **Every secret that is sent counts as a change,** with a new
  `revision` and `in_use` while it sounds, also if it is the one that is stored: so nobody learns
  whether a guess was right.
- **Accepted is not heard.** What is wrong comes afterwards as `problem`, and in `state`. The new
  settings stay; nothing goes back by itself. `waitingFor` is a fixed sentence while nothing is
  wrong and nothing sounds yet, such as "Waiting for sound from 192.0.2.20. Start it there now."
- `managedBy` (`nmos`, `avdecc`): a controller sets it, and `locked` names the fields that nobody
  else changes meanwhile.
- `startOn`: where an input begins when its sender begins. Null, which is the default: nothing
  sounds by itself. At an output it is `invalid_request`.
  - It never interrupts: if something plays, starts or is paused there, it does not begin. A player
    that is only stopped does not hold it up; its route stays, so whoever plays it then hears both.
  - **Two times count here: 30 seconds and 10 minutes.** Up to 30 seconds after its sender broke
    off, a line still counts as sounding at a Stop. After 10 minutes without its sender, its next
    start is a new event. So a doorbell that rang 5 minutes before a Stop is heard at its next ring.
  - **A `stop` in a room pauses it there,** for each line that sounds there at that moment, also
    through a bus, or is on its way there. So is one whose sender broke off less than those 30
    seconds ago. Of a group it is paused in every room of that Stop, if it sounds in one of them;
    two Stops in one list each count for themselves. The line then stays silent there, also if its
    sender breaks off and comes back, or something else is played there meanwhile. A line that was
    silent at that moment, such as a doorbell, is not touched: its next start is a new event. An
    `unroute` pauses nothing.
  - The pause ends with whatever brings the line there, such as a `route`, also through a bus and
    also from an automation, but never one that was wished before the Stop or is the repeat of such
    a one; with `startOn` or `enabled: true` in a `change_line` for it, also if the value stays the
    same; or when its sender was away for those 10 minutes without a break. A line that is switched
    off, or has new settings and no sender yet, counts as away. It holds over a restart of the
    engine, and the 10 minutes then begin anew, but not the 30 seconds.
  - **Everybody with `view` sees it:** `pausedByStop` at the input names the outputs. A client says
    there "Stopped here. It no longer begins by itself.", with one button that sends an ordinary
    `route` of this input to this output. The end is news like any other; no client counts the 10
    minutes.
- `show` is what has to be typed into the other device, and what the engine has picked itself. Never
  a secret.
- An address at home is checked again at each connection, because a name can point somewhere else
  later.
- `withoutExactSync` at a Cast speaker: play there anyway, though not in exact sync. Nobody is asked
  at each start.

**Errors name every field at once:** `fields_invalid` with `fields: [{key, code, message,
confirm}]`.

- `message` is always a fixed sentence of the engine, also in `problem`: never what somebody sent, a
  text from a device or an address with a password. An `unknown` key is not repeated; that error has
  no `key`. A kind can have codes of its own.
- With `check`, fields that nobody has filled in yet are `missing` too. A client shows an error only
  at a field that the person has left, and all of them after "Add".
- **`confirm` is a question to the person.** An example is `hidden_part`: "This address has a hidden
  part. If it contains a password, do not use it: anybody in your network can read it." After a yes,
  a client sends the same request again with `confirm: ["hidden_part"]`. That counts only for this
  request, and never when a stored line is opened. `warnings` at the line then says it for as long
  as it is true. Without `confirm` in the error, no client offers a yes, and none ever sends one by
  itself.

**Secrets are written, never read back.**

- `settings` in an answer never has one. `secrets` names those that are set. **That, `secret_needed`
  and `secret_not_readable` stand only here, where `setup` is needed,** never in `state`, `details`,
  `changes`, `watch` or `log`; there such a line has only the reason `settings_missing`.
- **Any change of the settings forgets the stored secrets, unless every changed field has
  `keepsSecret`.** They must then come in the same change: `secret_needed`. So a forgotten mark
  costs one more typing, and never sends a password to another computer. A client sees it coming
  from `line_kinds` and says it at once at the password.
- **Never marked `keepsSecret`, whatever a kind says:** address, port, path, the part after the `?`,
  user name, protocol, encryption or its checking, network card. `name`, `enabled` and `startOn` are
  no settings and forget nothing.
- **A secret never travels without its destination.** A `change_line` that carries a secret has, in
  the same `settings`, also every setting of this kind without `keepsSecret`; one that was left open
  is `null`. The engine stores all of it in one step. If one is missing: `fields_invalid`, which
  names each of them with `missing`, and nothing is stored, neither the secret nor anything else. A
  client that does not know such a key says "Update this app". `revision` is compared first. The
  values are those that the person SAW while typing; a client never fills them in from a newer
  `current`, because no engine can notice that. A `null` for a secret that is made carries none and
  needs nothing. For `add_line` the same holds. **A kind with a secret has no destination that the
  engine picks:** host and port are what a person chose, or a default that is fixed in `line_kinds`.
  So a `null` always means the same place that the person saw.
- **What stands for a hidden part of an address is a mark, never a value.** An address that comes
  back with it is refused with `hidden_part_missing` at the field: "Paste the whole address again."
  No `confirm` helps against that; `hidden_part` is the question above and another thing. An address
  without the part looks to the engine like any shorter one, so that nothing is dropped is a duty of
  the client. The hidden part is a secret itself: to change only the password, a person types both
  again, and a new address without a password forgets both. A client says beside the field: "This
  address may hold a password, so Cassist does not show all of it."
- With `make`, `null` means "make a new one". It comes back once, in `made`, only in this
  one answer, with `Cache-Control: no-store`. If that answer is lost, `change_line` makes another.
  Such a secret can be replaced, and goes only with its line.
- **At each login the engine compares again** what the secret was given for with what stands there
  now. If it differs, the secret is not sent, and `problem` says `secret_needed`. **A secret never
  follows a redirect to another host or port, or from TLS to a connection without it.**
- They lie in a closed folder, apart from the other settings. If that is not available, setting one
  is `secret_not_kept`, and a line that needs one says `secret_not_readable`; all others go on.
- **A user name or password inside an address never gets into `settings`:** a kind with fields of
  its own for them moves them there, any other refuses it at the field with
  `credentials_in_address`. A kind that cannot keep them yet says `no_passwords_yet`. The address is
  not repeated, neither in the error nor in the `log`, and no client keeps the pasted text. A key
  inside a `long_text`, such as `a=crypto` in an SDP, is `secret_in_text`.

**Music folders.** `folders` has those that were added, and the `places` in which one can be chosen.

- **Cassist only reads there.** It never writes, moves or deletes.
- **The places are decided at the computer Cassist runs on, never through this API:** otherwise a
  stolen device with `setup` could look through the whole disk. On Debian they are `/srv`, `/media`
  and `/mnt`; the rights of the files still count. Cassist's own folders are never in one. **The
  first release has no way to add a place.**
- Anything else is `place_not_allowed`. It is checked at each opening, also while playing, and links
  that lead out of a place are not followed. A drive that hangs ends after 4 seconds with
  `not_reachable`; at most two look at a time.
- `look_in_folder` gives names of folders, 200 on a page, never of files; `find` only those with
  this text. `music` is `not_sure` if the first 1,000 entries had none. Names that begin with a dot
  or hold control characters are left out.
- `books: true` marks audiobooks: 30-second buttons, and a place that is kept. A folder inside one
  that is there, or around it, is `already_there`. `browse` shows each folder at the top.
- `state`: `ok`, `reading` (just added), `missing`, `not_readable`, `empty`. **A folder that cannot
  be read never looks empty.** A drive that is not connected often leaves an empty folder behind, so
  `empty` can mean that too. The engine looks when somebody reads `folders` or plays from it, not on
  a timer.
