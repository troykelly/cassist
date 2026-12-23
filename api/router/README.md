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
- **Everything that sounds is a bus.** Every input is one, with the same `id`. A **created bus** has
  no sound of its own: what is routed into it is mixed, and it is routed on like an input.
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
- **No fixed number** of anything; `no_capacity` says when the computer cannot do more, and nothing
  that runs is ended for it. For now, a sound has at most 8 channels; more is refused, not cut.
- **`health`** of an input or output: `{state, forMs, message}`. `state` is `ok` or an open word
  such as `gaps`, `clock_unsteady`, `unreachable`; `message` is a fixed sentence for that word, such
  as "This speaker loses sound again and again. Check its Wi-Fi.", never with a name or address.
  `reason` says why something does not play; `health` says what is wrong although it may play.
  **`unknown`, if a kind can measure nothing, such as plain multicast; a client never shows that as
  good.** An output that nobody uses is `unknown` too, unless it was measured. More on request:
  `details` in section 3.
- **Open words** (`[a-z][a-z0-9_]{0,63}`) in `kind`, `state`, `connection`, `reason`, `sync`,
  `curve`, `can` and `code`. A client shows a general text for one that it does not know.
- **Names from outside are untrusted. The engine cleans them:** no control or direction characters,
  at most 255 bytes, cut at a whole character; an empty or invisible one becomes its kind and a
  number. If two devices claim the same id, the engine keeps the first. So one bad device cannot cut
  off every client.

## 2. Changing it: `apply`

A list of changes: **the engine accepts all of them or none.** Accepted is not heard: a new input
can still fail later, with a reason in the lists.

| Change | Fields |
| --- | --- |
| `createInput` | `inputKind` (`player`, `url`, `announcement`), `name`, `source`, `temporary`, `whenUnheard`, `ref`. It does not start: add a `transport` to the list |
| `createBus` | `name`, `channels` (1 to 8, default 2, fixed for the life of the bus), `ref` |
| `remove` | A created input or bus: its routes end. A group: only the name goes, and its outputs play on |
| `route` | `from`, `to`, `gain`, `mute`, `ifBusy`, `ifLate` (section 4). What is left out stays as it is, or begins with 0 and not muted |
| `setRoute`, `unroute` | The route, by `id` or by `from` and `to`: there is at most one for each pair |
| `setRoutes` | `to`, `from: [ids]`, `ifLate`: exactly these. A route that stays keeps its gain and mute. **Routes of temporary inputs stay** |
| `playHere` | `output`, `source`, `ifBusy`, `ifLate`, `ref`. **Without `source`** it finds or makes the player and routes it, but starts nothing; `changed: false` if it is there already |
| `fade` | A route, `gain` (or `mute: true` at the end), `ms`, `curve` |
| `crossfade` | `to` (output or bus), `out` and `in` (each an input or bus), `ms`, `curve` |
| `createGroup` | `name`, `outputs`, `ref` |
| `setGroup` | `group`, `name`, `outputs`: exactly these; or `add`, `take` for some |
| `transport`, `setVolume` | As in section 3 |
| `rename`, `setInput` | `name`; `whenUnheard`, `lead` |

- **`ref`:** a short name that the caller chooses, `"ref": "a"`. Later in the same list, `"ref:a"`
  stands wherever an input or bus is named. No id has a colon, so it cannot be mistaken.
- **`ifBusy`:** `refuse`, `mix` or `replace`, if an **output** has another route already. A bus is
  made for mixing, so it is never busy. **Left out, it is `refuse`** (`output_busy`), so nobody is
  interrupted by accident. Temporary inputs do not make an output busy. To remove an input or bus
  that plays somewhere needs `replace` too.
- **`playHere` is made by the engine,** so that no two clients make a player for the same room:
  1. If exactly one input that is not temporary goes to this output, and it is a player, that one
     plays, on all its outputs. So joined rooms stay together.
  2. Otherwise the player that the engine made for this output before, if it still exists and goes
     nowhere: it is routed again, with its repeat and shuffle.
  3. Otherwise a new one, named after the output ("Kitchen player"). If that name exists already, it
     gets a number ("Kitchen player 2").

  **If the player of case 1 is playing, paused or copying a book, `ifBusy` counts for it too:** with
  `refuse`, the music that somebody hears is not replaced (`output_busy`). `mix` is not possible
  there, because one player plays one thing; it is refused in the same way. If a created bus goes to
  this output, or a live input, or several inputs, it is busy: `output_busy`, and `replace` ends
  only their routes **here**, never the bus itself. The result has the `id` of the player, and `ref`
  works on it. So two silent rooms are joined with `playHere` (kitchen, `ref: "a"`) and `setRoutes`
  (living room, from `ref:a`) in one list. A `playHere` without `source` never interrupts, so
  `ifBusy` does not count for it if the output's own player is already there.
- **`playHere` on a group:** if exactly one input that is not temporary goes to every output of the
  group, and it is a player, that one plays. A room outside the group that shares this player hears
  the new music too. Otherwise the player that the engine made for this group before, or a new one
  ("Downstairs player"), takes over all its outputs, and `ifBusy` counts for each.
- **`source`** is what to play: an entry from `browse` (`{"id": ...}`) or a URL (`{"url": ...}`).
- **Groups:** `route`, `unroute`, `setRoute`, `setRoutes`, `playHere`, `fade`, `crossfade` and
  `setVolume` take a group wherever they take an output. The engine turns that into ordinary routes
  to each of its outputs, **all of them or none.**
  - `ifBusy` counts for every output of the group: if one is busy, `refuse` refuses all, and
    `current` says which.
  - **An output that is added** gets the routes that all others in the group share; `ifBusy` and
    `ifLate` count for it. **One that is taken out** loses exactly those, and is silent. The others
    go on without a gap.
  - `together`: whether all its outputs have the same routes now. If somebody plays something else
    in one room, the group stays, with `together: false`; the next `playHere` or `setRoutes` on the
    group brings it back.
  - An output can be in several groups ("Downstairs", "Whole house"). A Google speaker group is one
    output; if it is known that a device in it is in the same group here, that is refused with
    `overlap`.
- **`fade` and `crossfade` run in the engine** and go on if the client leaves. At the end of a
  crossfade, the route of `out` is gone. A new fade on the same thing begins at the gain of that
  moment, so there is no jump. Curves: `linear` and `equal_power`. A player that comes in starts
  only if the list says so (`transport`).
- **Every change of gain, mute or route is a short ramp,** also without `fade`. No client has to
  avoid a click.
- **Several clients:** `expect: {ID: REVISION}` for the outputs and buses that a client has looked
  at. If somebody changed one, all is refused with `stale`. A change in the kitchen does not refuse
  one in the bedroom.
- **State, not steps:** a route that exists, an `unroute` of one that is gone, a pause while paused:
  a success with `changed: false`.
- **The check and the change are one step,** so two clients that act at the same moment cannot both
  win.
- **`check: true`:** all checks and errors, no effect, no entry in the history. The answer has
  `wouldEnd: [routes]`. It is no promise.
- **A device that somebody else uses, or that is not found:** `route` is accepted and stays, with
  the reason `other_app`, `unreachable` or `not_taken`. **`playHere` is refused** with
  `output_in_use`: "Something else is using this speaker." Nothing takes a device by itself, also
  not after a restart.
- A bus that would feed itself, directly or in a circle, is refused with `loop`.
- **AES3 (ST 2110-31) is never touched:** no gain, mute, fade or mix; `format_unsupported`.
- **New settings** of an established input or output (address, port) are not in this list. They
  belong to the setup of streams, a text of its own that does not exist here yet, because they
  cannot be undone together with others.

## 3. Transport, volume, news

- `transport`: an `input` and an `action`: `play` (with `source`, or without it: the same as
  `resume`), `pause`, `resume`, `next`, `previous`, `stop`, `seek`, `repeat`, `shuffle`,
  `cancelPreparing`. A live input cannot be stopped or paused; Stop in one room ends its route to
  that room.
- `output`: `volume` (an output or a group), `correction`.
- **Volume of a group:** the volume of its loudest output. Setting it changes all in proportion: 40
  and 20 become 60 and 30. The engine remembers the proportion, also at 0, so nothing is lost by
  turning down and up again. An output whose volume is not known is left alone. Each output keeps
  its own volume, which can be set alone.
- **`details`:** an input or output; its `health`, counters since it was opened as `{key, label,
  value}` (`frames_lost`, `frames_late`, `silence_ms`, `stalls`, `connections`, `clock_error_ns`
  ...), and the last events as `{at, event, listener, reason, value}`. Whole numbers only, with the
  unit in the key. It stays on this computer; reports to us are a separate choice of the owner, off
  by default. For "what is wrong with this speaker?". No names, titles or addresses.
- **`state`:** everything at one moment: `{engineInstance, at, inputs, buses, outputs, groups,
  routes}`, in pages that belong together. `at` is opaque.
- **`changes`,** for HTTP programs and agents, so that nobody has to ask again and again: `{at,
  timeoutMs}` answers when something is newer, or after at most 25 seconds: `{at, changed: {inputs,
  buses, outputs, groups, routes}, removed: {the same}, resync}`. Without news, the same `at` and
  empty lists. `resync: true`: read `state` again.
- **`browse`:** the library in pages, with the rules of today: one root, entries `{id, kind, title,
  lasting}`. `lasting` says whether the `id` may be stored.
- **The answer of `apply`:** `{accepted: true, at, changed, results: [{changed, id, warning}]}`, one
  result for each change, in order. `warning` is null, or `{code, message}` with a fixed sentence.
- A new `delayMs`, `forMs`, `syncInSeconds`, position or `leftMs` of a fade alone is no news.
- **`watch`,** for our apps: one for all lists, `{at, changed: {...}, removed: {...}, more}`. A new
  one begins with an empty list. `more: false` comes when everything was sent that existed at its
  beginning; from then on, both ends of every route are known to the client. The engine sends at
  most 8 messages a second and 16 KiB each, so that acknowledgements never break a limit.
  `resync_required` means: begin again.
- **`requestId`** (1 to 64 characters) in `apply`, `transport` and `output`; our apps always send
  one. The same id and content from the same client within 10 minutes gets the first answer with
  `repeated: true`, and nothing happens twice. Other content: `request_id_reused`. The client sends
  along the `engineInstance` that it saw **at the first try, and keeps it together with the
  `requestId`;** if it sent the present one after a restart, the engine would take the call for a
  new one and do it twice. With the old one it gets `outcome_unknown`, and reads the state. This
  replaces the block of 60 seconds. **`ask: true` with a `requestId`** only asks: the first answer,
  or `not_received`, and nothing is done. For a client that comes back late: the same call without
  `ask` would start the music now, perhaps minutes after somebody wanted it.
- One transport command at a time for each input, one volume for each output. A `stop` is always
  taken.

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
  stays, with the reason `not_taken`, until somebody starts it.
- **A player that nobody hears:** `whenUnheard`. `pause` for files and books: `paused` with
  `no_output`, and it goes on only when somebody presses play. `continue` for a URL. A bus that goes
  nowhere does not count as hearing.
- A live input that stops sending is `waiting`. Its sound comes back by itself with the sender, once
  its clock is locked.
- An announcement is a file or URL with `temporary: true` and `ifBusy: mix`. `duck` (the others get
  quieter meanwhile) is named here and built later. There is no speech from text in the engine.

## 6. Clients and rights

- Each client is paired on its own: app, Home Assistant, web interface, each agent, each script.
  - `view`: all lists. **That includes the names of all devices and what plays in every room;**
    whoever pairs a client is told that.
  - `control`: created inputs, buses and groups (also those of others), routes, fades, transport,
    volume.
  - `setup`: established inputs and outputs, `correction`, and the hosts at home that a URL may
    name.
- **A URL** with `control`: the internet, and at home only hosts allowed in setup
  (`host_not_allowed`). Checked after the name is looked up, and after each redirect. An address with a user name or a password in it is refused with
  `credentials_in_address`.
- `outputs` at each pairing: `"all"` or a list. The field is there from the start, and always
  `"all"` for now.
- **`log`:** `{at, time, client, clientName, operation, changes: [{kind, from, to}]}`, newest first,
  about 500. Ids only. With `view`.

**Browsers do not work today.** The engine refuses every request with `Origin` or `Cookie` on
purpose, and wants an `Authorization` header, which a browser cannot set for a WebSocket. A browser
also cannot check our pinned key. So the web interface needs its own way in, which must not weaken
the others:

1. **The engine serves the page itself,** from the same address as the API. Requests are taken only
   if `Origin` is exactly that address. No other website can use the API.
2. **Pairing** with the same one-time code. The browser then gets a session in a cookie that scripts
   cannot read (`HttpOnly`, `Secure`, `SameSite=Strict`), never a token in the page's storage. Each
   browser is a paired client with rights, and can be removed. A change needs the `Origin` check as
   well as the cookie.
3. **The web interface is served over HTTPS**. Port 80 only sends browsers on to it. For the first
   set-up the engine makes a certificate itself, and the browser warns; the page says so in plain
   words. Afterwards a real one comes by ACME, with DNS-01 by default and Cloudflare first. The
   cookie is always `Secure`.

**This way in is for browsers only.** The app and Home Assistant keep their pinned TLS and their
`Authorization` header as they are, and the engine never accepts a cookie there, nor their token
over plain HTTP. **Their pinned identity is a key of its own and must survive every change of the
browser certificate.** None of this is built or tried.

## 7. Errors

`{code, message, next, change, field, id, current, retryAfterMs}`. `change` is the place in the list, from 0.
`message` and `next` are **fixed sentences for each code**, in plain English: "This output already
plays something." and "Send ifBusy: replace to play this instead, or mix to add it." **Never a name,
title, address or secret in them:** those come from outside, and an AI could read them as an order.
`current` has ids and revisions of what is there now. Our apps show their own words for a `code`
that they know.

## 8. One source for all clients

- `api/router/operations.json` has each operation once: name, schemas, right, description. **From it
  are made** the WebSocket messages, the HTTP paths with an OpenAPI file, and the MCP tools. A test
  compares them.
- Clients ignore unknown fields in answers. The engine refuses unknown fields in requests
  (`unknown_field`, with its name).
- Casting **from** the phone by Android's own Cast dialog ("Cast to ...") is not in this text. The
  app keeps a place for it, and the session that builds Google Cast owns that part.
- One header, `Cassist-Router: 1`, for everything. An older client sees one player, as today, and
  never a word that it does not know.
- The app and Home Assistant use WebSocket only, as docs/ws-routing.md says. No fractions in
  numbers.

## 9. Messages over WebSocket

The connection is that of the [app protocol](../app-wire/README.md), with the header above. `messages` in operations.json has
the form of each message, and the examples have one of each.

- A request: `{type: "request", id, op, timeoutMs, body}`. `op` is `router.` and the name of the operation, such as `router.apply`.
- The answer: `{type: "result", id, body}`, or `{type: "error", id, error}` with the error of section 7. A client that does not know
  the `code` takes it as a refusal without effect. `retryAfterMs` has a number for `rate_limited` and `unavailable`, and is null for all others.
- `watchEvent`, `watchAck`, `watchClose` and `watchEnd` as in the app protocol.
- At most 4 requests are open at a time. One place is only for `router.transport` with `action: "stop"`, so a stop is always taken. A stop
  inside `apply` is an ordinary change.
- A request has at most 8 KiB, a message of the watch 16 KiB, any other answer 64 KiB, each as a whole.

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
