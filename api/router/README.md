# Router API · v1

Cassist is a router: inputs, buses, routes and outputs. This is the one API for the apps, Home
Assistant, the web interface, AI agents and other programs. **It is a contract. Nothing of it is
built yet,** and no text here says that a protocol or a device is supported.

[operations.json](operations.json) has every operation with its schemas, rights, descriptions and
errors. The messages over WebSocket, the HTTP paths and the tools for AI agents are to be made from
it. [examples.json](examples.json) has good and wrong messages for all of them. Until both apps have
changed over, the [player messages](../app-wire/local-player.md) stay as they are.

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
| `inputs` | `id`, `name`, `kind`, `media`, `channels`, `created`, `createdBy`, `removable`, `temporary`, `state`, `reason`, `forMs`, `can`, `whenUnheard`, `lead`, `health`, `player` |
| `buses` | `id`, `name`, `media`, `channels`, `createdBy`, `state`, `reason`, `revision` |
| `outputs` | `id`, `name`, `kind`, `media`, `channels`, `available`, `connection`, `reason`, `listeners`, `members`, `volume`, `can`, `delayMs`, `sync`, `syncInSeconds`, `correctionMs`, `correctionRange`, `health`, `revision` |
| `groups` | `id`, `name`, `outputs: [ids]`, `together`, `volume`, `createdBy`, `revision` |
| `routes` | `id`, `from`, `to`, `media`, `gain`, `mute`, `fade`, `state`, `reason` |

- `media` is `["audio"]` for now, so that video needs no new form later.
- Input `state`: `stopped`, `playing`, `paused`, `failed` for a player; `playing`, `waiting`,
  `failed` for the others. `reason` and `forMs` say why and for how long.
- `player`: null, or `track`, `queue`, `modes`, `tags`, `preparing`, `skipped` with the meaning of
  today. A book can be copied while something else still plays.
- `can`: what works now, so that nobody has to guess.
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
  those of temporary inputs.
- **No fixed number** of anything, except 200 outputs in a group; `no_capacity` says when the
  computer cannot do more, and nothing that runs is ended for it. For now, a sound has at most 8
  channels; more is refused, not cut.
- **`health`** of an input or output: `{state, forMs, message}`. `state` is `ok` or an open word
  such as `gaps`, `clock_unsteady`, `unreachable`; `message` is a fixed sentence for that word, such
  as "This speaker loses sound again and again. Check its Wi-Fi.", never with a name or address.
  `reason` says why something does not play; `health` says what is wrong although it may play.
  **`unknown`, if a kind can measure nothing, such as plain multicast; a client never shows that as
  good.** An output that nobody uses is `unknown` too, unless it was measured. More on request:
  `details` in section 3.
- **Open words,** with those known today under `words` in operations.json (`[a-z][a-z0-9_]{0,63}`)
  in `kind`, `state`, `connection`, `reason`, `sync`, `can` and `code`. A client shows a general
  text for one that it does not know.
- **Names from outside are untrusted. The engine cleans them:** no control or direction characters,
  at most 255 bytes, cut at a whole character; an empty or invisible one becomes its kind and a
  number. If two devices claim the same id, the engine keeps the first. So one bad device cannot cut
  off every client. **In a request,** a name of only spaces or invisible characters is refused.

## 2. Changing it: `apply`

A list of changes: **the engine accepts all of them or none.** Accepted is not heard: a new input
can still fail later, with a reason in the lists.

**The changes are worked through in order. Each one sees the result of those before it,** and only
the result of the whole list is heard. So `unroute` and then `route` finds the output free, and a
`route` from something that was removed before it is `not_found`. If the same thing is set twice,
the last one counts. `expect` is compared with the state before the list.

| Change | Fields |
| --- | --- |
| `createInput` | `inputKind` (`player`, `url`, `announcement`), `name`, `source`, `temporary`, `whenUnheard`, `ref`. It does not start: add a `transport` to the list |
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
| `transport`, `setVolume` | As in section 3 |
| `rename`, `setInput` | `name`; `whenUnheard`, `leadMs` |

- **`ref`:** a short name that the caller chooses, `"ref": "a"`. Later in the same list, `"ref:a"`
  stands wherever that input, bus or group is named. No id has a colon, so it cannot be mistaken.
  The same `ref` twice is refused.
- **`ifBusy`:** `refuse`, `mix` or `replace`, if an **output** has another route already. A bus is
  made for mixing, so it is never busy. **Left out, it is `refuse`** (`output_busy`), so nobody is
  interrupted by accident. Temporary inputs do not make an output busy. To remove an input or bus
  that plays somewhere needs `replace` too (`in_use`).
  - It counts for a **new** route. If the route exists already, `refuse` and `mix` change nothing
    for the others.
  - `replace` ends all other routes to this output, except those of temporary inputs. It never
    ends the inputs or buses themselves, and nothing in other rooms.
  - If the members of a Google speaker group are known, it counts for them too: a route to that
    group takes the speaker away from what plays there.
- **`playHere` is made by the engine,** so that no two clients make a player for the same room:
  1. If a player goes to this output, and no other input or bus that is not temporary does, that one
     plays, on all its outputs. So joined rooms stay together.
  2. Otherwise the player that the engine made for this output before, if it still exists and goes
     nowhere: it is routed again, with its repeat and shuffle.
  3. Otherwise a new one, named after the output ("Kitchen player"). If that name exists already, it
     gets a number ("Kitchen player 2").

  | What is there | `refuse` (default) | `mix` | `replace` |
  | --- | --- | --- | --- |
  | Nothing, or the player of rule 1, stopped | plays | plays | plays |
  | The player of rule 1 plays, is paused or copies a book | `output_busy` | `output_busy`: one player plays one thing | that player plays the new source |
  | Something else, without the player that the engine made for this output | `output_busy` | its player is added | the other routes **here** end, its player plays |
  | Something else, and that player too | `output_busy` | it plays the new source if it is stopped; otherwise `output_busy` | the other routes here end, it plays |

  - **Paused counts as playing,** also with the reason `no_output`: a place in a book is not lost
    without a question. A paused player of rule 2 is therefore busy too.
  - **Without `source`** it only prepares: the player is found or made, and routed. It never
    interrupts, so `replace` is refused with `invalid_request`. If that player is there already:
    `changed: false`.
  - The result has the `id` of the player, and `ref` works on it. So two silent rooms are joined
    with `playHere` (kitchen, `ref: "a"`) and `setRoutes` (living room, from `ref:a`) in one list.
- **`playHere` on a group:** the same rules, with "goes to every output of the group" in place of
  "goes to this output". If another input also plays in only some of its rooms, those rooms are
  busy. A player that the engine made for the group before is used again only if it goes nowhere
  outside the group; otherwise there is a new one ("Downstairs player"). In rule 1, a room outside
  the group that shares the player hears the new music too. If one speaker of the group cannot be
  reached, all is refused, and `id` names it.
- **`source`** is what to play: an entry from `browse` (`{"id": ...}`) or a URL (`{"url": ...}`).
- **Groups:** `route`, `unroute`, `setRoute`, `setRoutes`, `playHere`, `fade`, `crossfade` and
  `setVolume` take a group wherever they take an output. The engine turns that into ordinary routes
  to each of its outputs, **all of them or none.**
  - `setRoute`, `unroute` and `fade` act on the routes that are there; if there is none at all,
    `setRoute` and `fade` get `not_found`. A `crossfade` needs `out` in every room.
  - `ifBusy` counts for every output of the group: if one is busy, `refuse` refuses all, and
    `current` says which.
  - **An output that is added** gets the routes that all others in the group share; `ifBusy` and
    `ifLate` count for it. **One that is taken out** loses exactly those, also if they
    came through another group, and is silent. The others go on without a gap. The last output
    cannot be taken out (`invalid_request`); remove the group instead. The same id in `add` and
    `take` is refused too.
  - `together`: whether all its outputs have the same routes now. If somebody plays something else
    in one room, the group stays, with `together: false`; the next `playHere` or `setRoutes` on the
    group brings it back.
  - An output can be in several groups ("Downstairs", "Whole house"). A Google speaker group is one
    output; if it is known that a device in it is in the same group here, that is refused with
    `overlap`.
- **`fade` and `crossfade` run in the engine** and go on if the client leaves. At the end of a
  crossfade, the route of `out` is gone. A new fade on the same thing begins at the gain of that
  moment, so there is no jump. A `setRoute` during a fade ends it, and so does the end of the route.
  Meanwhile, `gain` is that of the moment when the message was made. Curves: `linear` (left out: for
  `fade`) and `equal_power` (for `crossfade`). **A crossfade never fades into silence:** without
  `ifLate`, or with `adjust`, the old sound goes on, and the fade begins when the new one is in
  sync. If that never happens, because an address fails or a sender is missing, the old sound stays,
  and the route of `in` shows the reason. A client shows that, and does not wait for an end. A
  player that comes in starts only if the list says so (`transport`).
- **Every change of gain, mute or route is a short ramp,** also without `fade`. No client has to
  avoid a click.
- **Several clients:** `expect: {ID: REVISION}` for the outputs, buses and groups that a client has
  looked at. If somebody changed one, all is refused with `stale`. **A `revision` changes** when a
  route to it begins or ends, or its gain or mute changes; that of a group, when its name or outputs
  change. Volume, name of an output, health and position do not count. Other ids are refused. A
  change in the kitchen does not refuse one in the bedroom.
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
    restart or on a timer. News from the device may change the reason, but start no sound.
  - **Every `route`, `setRoutes` and `playHere` looks again whether the device is free now,** also
    if the route exists already, and connects if so (`changed: true`). That is how a person starts a
    route that waits.
- A bus that would feed itself, directly or in a circle, is refused with `loop`.
- **AES3 (ST 2110-31) is never touched:** no gain, mute, fade or mix; `format_unsupported`.
- **New settings** of an established input or output (address, port) are not in this list. They
  belong to the setup of streams, a text of its own that does not exist here yet, because they
  cannot be undone together with others.

## 3. Transport, volume, news

- `transport`: an `input` and an `action`: `play` (with `source`, or without it: the same as
  `resume`), `pause`, `resume`, `next`, `previous`, `stop`, `seek`, `repeat`, `shuffle`,
  `cancel_preparing`. A live input cannot be stopped or paused; Stop in one room ends its route to
  that room.
- `output`: `percent` (volume of an output or a group), or `correctionMs`. Outside
  `correctionRange` it is `invalid_request`; if that is null, `unsupported`.
- **Volume of a group:** the volume of its loudest output. Setting it changes all in proportion: 40
  and 20 become 60 and 30. The engine remembers the proportion, also at 0, so nothing is lost by
  turning down and up again. If one reaches 100, it stays there, and the proportion comes back on
  the way down. If all are at 0 and no proportion is known, all get the same. An output whose volume
  is not known is left alone; if none is known, `volume` is null, and setting it is `unsupported`.
  Each output keeps its own volume, which can be set alone.
- **`details`:** an input or output; its `health`, counters since it was opened as `{key, label,
  value}` (`frames_lost`, `frames_late`, `silence_ms`, `stalls`, `connections`, `clock_error_ns`
  ...), and the last events as `{time, event, listener, reason, value}`. Whole numbers only, with
  the unit in the key. It stays on this computer; reports to us are a separate choice of the owner,
  off by default. For "what is wrong with this speaker?". No names, titles or addresses.
- **`state`:** everything at one moment: `{engineInstance, at, inputs, buses, outputs, groups,
  routes}`, in pages that belong together, each at most 64 KiB. `at` is opaque. The engine keeps
  the moment for 30 seconds after the last page, for 4 readers of each client; then
  `cursor_expired`. A position is measured when its page is sent.
- **`changes`,** for HTTP programs and agents, so that nobody has to ask again and again: `{at,
  timeoutMs}` answers when something is newer, or after at most 25 seconds: `{at, changed: {inputs,
  buses, outputs, groups, routes}, removed: {the same}, resync}`. Without news, the same `at` and
  empty lists. `resync: true`: read `state` again. It comes too after a restart, or if the news is
  more than 64 KiB.
- **`browse`:** the library in pages, with the rules of today: one root, entries `{id, kind, title,
  lasting}`. `lasting` says whether the `id` may be stored.
- **The answer of `apply`:** `{accepted: true, at, changed, results: [{changed, id, warning}]}`, one
  result for each change, in order. `warning` is null, or `{code, message}` with a fixed sentence.
  `id`: for `playHere` the player; for `create...` what was made; for `route`, `setRoute`, `unroute`
  and `fade` the route; for `crossfade` the new route; else what was named. For changes of routes on
  a group it is null.
- A new `delayMs`, `forMs`, `syncInSeconds`, position or `leftMs` of a fade is no news if only time
  has passed. **A jump of the position is news:** a seek, a pause, a stall, as in the [player
  messages](../app-wire/local-player.md).
- **`watch`,** for our apps: one for all lists, `{at, changed: {...}, removed: {...}, more}`. A new
  one begins with an empty list. `more: false` comes when everything was sent that existed at its
  beginning; from then on, both ends of every route are known to the client. The engine sends at
  most 8 messages a second and 16 KiB each, so that acknowledgements never break a limit.
  A larger change is split, with `more: true` until all of it was sent. Things come before the
  routes that need them, and removed routes before removed things. A client that has not
  acknowledged for 10 seconds, or for which too many removed ids would have to be kept, gets
  `watchEnd` with `resync_required`: begin again after 1 second, then after 2, 4 and so on up to 30.
- **`requestId`** (1 to 64 characters) in `apply`, `transport` and `output`; our apps always send
  one, a new one for each new action, with the `engineInstance` that they saw then. Both are kept
  together.
  - The engine keeps the answer for 10 minutes. The same id and content from the same client gets it
    again with `repeated: true`, and nothing happens twice. While the first is still running, the
    second waits for the same answer. Refusals are kept too, except `rate_limited`, `unavailable`,
    `deadline_exceeded` and `cancelled`. Other content: `request_id_reused`.
  - With an old `engineInstance`: `outcome_unknown`.
  - **`ask: true`** only asks: the first answer, or `not_received`. Nothing is done.
  - **A client repeats by itself only within 10 seconds of the person's action,** with the same id,
    content and `engineInstance`, as the same paired client and on the same way: never first at home
    and then through the cloud. Music that begins minutes later would surprise people.
  - **After that it only asks,** and shows the truth. From 9 minutes on, or with `outcome_unknown`,
    it reads the state, says "not sure", and never repeats: close to 10 minutes, `not_received`
    could be untrue.
  - The engine keeps at least 256 answers for each client. If it had to drop one earlier, an id that
    it does not know gets `outcome_unknown` for the next 10 minutes, also without `ask`, if it could
    be that one.
- **One transport command at a time for each input,** and one volume for each output. The next ones
  wait in order, at most 4, then `rate_limited`. **A `stop` is always taken: it also drops every
  `play` for this input that still waits,** for example for slow storage, also one from an `apply`.
  If that one has no answer yet, it gets `cancelled`.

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
  short one for a microphone; `null` gives it back to the engine. If a new output needs more than
  there is:
  - `ifLate: "adjust"` (default): the others go on untouched. **The new output stays silent until it
    is in sync,** with `sync: joining` and `syncInSeconds`.
  - `ifLate: "play_late"`: it plays at once, but not in sync, `sync: out_of_sync`. Whoever hears two
    rooms hears an echo.
  - `ifLate: "gap"`: one short gap in all outputs of this bus, and then sync. Only when somebody
    asks for exactly that.
  - `ifLate: "refuse"`: `lead_too_long`, for example for a microphone.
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
- After a restart, players are stopped, and a routed live line sounds again by itself. **A speaker
  that somebody else uses is never taken.** A speaker that is free, but that the engine would have
  to *take*, such as a Cast device, is not taken for a live line after a restart either: the route
  stays, with the reason `not_taken`, until somebody plays or connects it again.
- **A player that nobody hears:** `whenUnheard`. `pause` for files and books: `paused` with
  `no_output`, and it goes on only when somebody presses play. `continue` for a URL. A bus that goes
  nowhere does not count as hearing.
- A live input that stops sending is `waiting`. Its sound comes back by itself with the sender, once
  its clock is locked.
- **Temporary inputs** go when they have ended or failed, or when for 10 minutes nobody has started
  or heard them. An `announcement` is a file or URL that is always temporary; route it with `ifBusy:
  mix`. `duck` (the others get quieter meanwhile) is named here and built later. There is no speech
  from text in the engine.

## 6. Clients and rights

- Each client is paired on its own: app, Home Assistant, web interface, each agent, each script.
  - `view`: all lists. **That includes the names of all devices and what plays in every room;**
    whoever pairs a client is told that.
  - `control`: created inputs, buses and groups (also those of others), routes, fades, transport,
    volume.
  - `setup`: `rename` of outputs and established inputs, `leadMs` of established inputs,
    `correctionMs`, and the hosts at home that a URL may name.
  - A pairing from before this API keeps what it has: reading becomes `view`, controlling becomes
    `control`. The release that brings this tells the owner what `view` now shows. None gets
    `setup`.
- **A URL** with `control`: only `http` and `https`, without a user name or a password
  (`credentials_in_address`).
  - **Allowed are the internet, and at home only the hosts that the setup names**
    (`host_not_allowed`). At home is every address that is not public: private, link-local,
    loopback, multicast, and their IPv6 forms. The engine's own addresses are always refused.
  - The engine looks the name up once, checks **every** address it gets, and connects to exactly the
    address that it checked. The same for each redirect, at most 5, never from `https` to `http`,
    and for every address in a playlist. What fails after `accepted` becomes the `reason` of the
    input.
- `outputs` at each pairing: `"all"` or a list. The field is there from the start, and always
  `"all"` for now.
- **`log`:** `{at, time, client, clientName, operation, changes: [{kind, id, from, to}]}`, newest
  first, about 500. Ids only. With `view`.

**Browsers do not work today.** The engine refuses every request with `Origin` or `Cookie` on
purpose, and wants an `Authorization` header, which a browser cannot set for a WebSocket. A browser
also cannot check our pinned key. So the web interface needs its own way in, which must not weaken
the others:

1. **The engine serves the page itself,** from the same address as the API, over HTTPS. Port 80 only
   sends browsers on to it, and never takes a code or a cookie. For the first set-up the engine
   makes a certificate itself, and the browser warns; the page says so in plain words, and to look
   for `https` before typing the code. Afterwards a real one comes by ACME, with DNS-01 by default
   and Cloudflare first.
2. **A code of its own kind.** `cassist-engine player pair --browser` shows 10 characters, as
   `XXXXX-XXXXX`, from 32 that are hard to confuse. It lives 5 minutes, works once, and dies after 5
   wrong tries by anybody. A new one ends the old one. The rights belong to the code: `control`, or
   `view` with `--view-only`, or `setup` only if the owner asks for it with `--setup`. The very
   first set-up uses `--first-setup`: also `setup`, but only if the engine has never had a pairing,
   otherwise `not_first_setup` and no code. Wrong, used and ended get the same answer. It is never
   in an address, a log or an error.
3. **`POST /v1/browser/pair` with `{code, name}`** (a name of at most 128 bytes) makes a session: a
   cookie `__Host-cassist` with 256 random bits, `Secure`, `HttpOnly`, `SameSite=Strict`, `Path=/`,
   without `Domain`. The engine keeps only its hash. It is **a paired client like any other:** the
   same list, the same rights, the same 90 days after the last use, and removing it ends open
   connections at once. `POST /v1/browser/leave` ends the own one. `GET /v1/browser/session` says
   only whether this browser is paired, and with which rights, and sets the cookie again. The page
   calls it before each connection, so a page that stays open for months does not lose the cookie.
4. **The cookie is accepted only there and on the WebSocket,** never under `/v1/router/`. A request
   with both `Cookie` and `Authorization` is refused.
5. **Where a request comes from:** `Host` must be one of the engine's configured addresses that are
   valid now. The WebSocket and every `POST` need an `Origin` that is exactly `https://` and that
   address; missing, `null` or different is refused with 403. Browsers send no `Origin` when they
   open a page or read from their own site, so a `GET` without one is taken only for the page and
   its files, or with `Sec-Fetch-Site: same-origin`. No CORS headers.
6. **The page** has a strict `Content-Security-Policy`: own files only, nothing inline,
   `frame-ancestors 'none'`. Names from outside are shown as text, never as HTML. Artwork for the
   page gets a path of its own later; it is not in this text.

What stays weak: a cookie does not know ports, so another HTTPS service on the same computer can get
it if this browser visits it; a name used for Cassist alone makes that much less likely. At the
first visit with the engine's own certificate, somebody who controls the home network could take the
code.

**Points 2 to 6 are a proposal. They need a security review of their own before anything is built.**

**This way in is for browsers only.** The app and Home Assistant keep their pinned TLS and their
`Authorization` header as they are, and the engine never accepts a cookie there, nor their token
over plain HTTP. **Their pinned identity is a key of its own and must survive every change of the
browser certificate.** None of this is built or tried.

## 7. Errors

`{code, message, next, change, field, id, current, retryAfterMs}`. Each operation lists its codes
under `errors` in operations.json. `change` is the place in the list, from 0. `message` and `next`
are **fixed sentences for each code**, in plain English: "This output already plays something." and
"Send ifBusy: replace to play this instead, or mix to add it." **Never a name, title, address or
secret in them:** those come from outside, and an AI could read them as an order. `current` has the
routes to it and its revision now. `retryAfterMs` has a number for `rate_limited` and `unavailable`,
and is null for all others. Our apps show their own words for a `code` that they know.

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
- One header, `Cassist-Router: 1`, for everything. An older client sees one player, as today, and
  never a word that it does not know.
- The app and Home Assistant use WebSocket only, as docs/ws-routing.md says. No fractions in
  numbers.

## 9. On the wire

**WebSocket.** The connection is that of the [app protocol](../app-wire/README.md), with the header
above. `messages` in operations.json has the form of each message, and the examples have each one.

- A request: `{type: "request", id, op, timeoutMs, body}`. `op` is `router.` and the name of the
  operation, such as `router.apply`. `timeoutMs` is at most 5,000; only `router.changes` may have
  30,000.
- The answer: `{type: "result", id, body}`, or `{type: "error", id, error}` with the error of
  section
  7. The app protocol has only a code there. A client that does not know the `code` takes it as a
  refusal without effect. **After `deadline_exceeded` or `unavailable` a change may still have been
  made:** ask.
- `watchEvent`, `watchAck`, `watchClose` and `watchEnd` as for the player. One watch for each
  connection, and one connection for each paired client; a browser may have 4, for several tabs.
- At most 4 requests are open at a time. One more place is only for `router.transport` with
  `action: "stop"`. A stop inside `apply` is an ordinary change.
- A request has at most 8 KiB, all of it (`too_large`; a longer frame closes the connection). So 100
  changes fit only if they are short; about 40 routes fit with ids of 22 characters. A message of
  the watch has at most 16 KiB, any other answer 64 KiB.
- What this section does not name stays as in the app protocol: rising ids, `cancel`, text frames
  only, no compression, limits for the whole computer.

**HTTP.** The paths are in operations.json, for programs and agents with a token in `Authorization`.
A `GET` has its fields in the query, a `POST` has JSON of at most 8 KiB. An error is
`application/problem+json` ([RFC 9457](https://www.rfc-editor.org/rfc/rfc9457)): `{type, title,
status, error}`, with `type` `/problems/` and the code, `title` the message, `status` from
operations.json, and `error` that of section 7. 401 is as in v1; 429 and 503 also have
`Retry-After`.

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
