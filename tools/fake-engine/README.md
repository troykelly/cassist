<!-- SPDX-License-Identifier: Apache-2.0 -->

# Fake engine

A made-up Cassist engine for people who write a client: the app, the web page, Home Assistant or another program. It keeps the rules of [the router API](../../api/router/README.md), but it plays nothing and knows no real device. Never use it as a server: it listens on this machine only and accepts any bearer token.

It needs Python and no packages. One of its tests also needs `openssl`, and is left out without it. It was tried on Linux only.

```sh
tools/fake-engine/server.py --port 8787 --page FOLDER --world home
```

The page and the API are on the same address: WebSocket at `/v1/app`, HTTP under `/v1/router/`, the page at `/`, and what a page uses under `/v1/browser/`.

| Option | Meaning |
| --- | --- |
| `--world` | `empty`, `home` (5 outputs), `studio` (12 outputs) or `crowded` (200 outputs with long and foreign names) |
| `--right` | `view`, `control` or `setup` (left out): what every client may do |
| `--real-fades` | A fade and a crossfade take their time, and `gain`, `leftMs` and `fade` move with it. Without it, they are at their end at once. |
| `--need-pairing` | A browser pairs with the printed code, as in section 6 of the API text. It works once, within 5 minutes. Such a browser has only `/v1/browser/`. Without this option, every browser counts as one paired browser. |
| `--certificate` | A PEM file with a certificate and its key, for HTTPS |
| `--allow-origin` | Another address that a page may come from, for example a development server |

Over plain HTTP the cookie is called `cassist` and is not `Secure`; with `--certificate` it is `__Host-cassist`, as in the text.

## Make something go wrong

Send these with `POST` and a JSON body. They are not part of the API.

| Path | Body | What happens |
| --- | --- | --- |
| `/fake/pretend` | `{"id": "out-kitchen", "available": false}` | The speaker is gone. Also `other_app`, `volume`, `sync`, `syncInSeconds`, `exactSync`, `volumeUnread`, `steps` (a speaker that knows only steps of so many percent, such as 6.25, and tells what it took only after `"reports": true`) and `stillHeard` (`{"ms": 4000}` or `null`; the fake does not end it by itself); for an input, `sending`; for a player with a track, `"starting": ["out-kitchen"]` with or without `startsInMs`, and `[]` when it is heard. |
| `/fake/search` | `{"slow": 3}` | The server answers a search after so many seconds, so the first answer has `searching`. With `"many": true`, both sources have more than 20 for "synthetic". |
| `/fake/sleep` | `{"works": false}` | An engine without a sleep timer: `sleep` is in no `can`. |
| `/fake/found` | `{"works": true}` | Speakers and other devices are found in the network: `offers` has them, and `offersWaiting` is true. `look` finds one more after 3 seconds. `false`: nothing is found. With `"moved": true`, one of them has another address, and so another `offer`. |
| `/fake/settings` | `{"kept": "not_reachable"}` | Settings cannot be kept, until `null` comes. New routes and the player of a `playHere` are made all the same, with `notOnDisk`, and are gone after `/fake/restart`; lasting set-up is refused. With `"secrets": false`, only secrets cannot. |
| `/fake/notice` | `{"kind": "update_went_back", "cause": "crashed", "from": "26.1.1", "to": "26.1.0"}` | One more notice. Any other `kind` is seen only with `setup`. |
| `/fake/meanwhile` | `{"changes": [{"kind": "route", "from": "in-studio", "to": "out-kitchen", "ifBusy": "mix"}]}` | Somebody else does this just before the next `apply`, `transport` or `output` is carried out: between the picture and the tap. Once. If it cannot be done, the next request gets that error. |
| `/fake/fail` | `{"code": "no_capacity"}` | The next request gets this error and changes nothing. |
| `/fake/disconnect` | `{}` | Every WebSocket and every stream is cut, without a word. |
| `/fake/resync` | `{}` | Every watch ends with `resync_required`. |
| `/fake/right` | `{"right": "view"}` | From now on, clients may only look. Every WebSocket is cut, streams end with `right_changed`, and a client learns its `right` when it begins again. |
| `/fake/code` | `{}` | Gives a new code for a browser. |
| `/fake/remove-sessions` | `{}` | Every paired browser is removed, and its streams end with `removed`. |
| `/fake/disk` | `{"works": false}` | With `{"works": true, "slow": true}`, a Stop has the warning `not_saved_yet` (with `"guarded": false` too, `not_guarded_yet`), and an `apply` that makes live sound quieter `saved: "still_saving"`. A removal cannot be saved: `leave` answers `not_on_disk` and keeps the cookie, and `session` says `leaving`. |
| `/fake/end` | `{"code": "moved"}` | Every stream of a browser ends with this word, for example `taken_over`, `moved` or `removed`. The pairing stays. |
| `/fake/silent` | `{}` | The streams that are open now stay open, but nothing comes any more, not even `alive`. |
| `/fake/library` | `{"lost": "library_gone"}` | The drive with the music is lost, also with `library_changed`, `library_io`, `path_refused` or `permission_denied`: what plays from it is `paused` with that `reason`, and nothing of it can be started. `{"lost": null}`: it is back, and somebody has to press Play. What is wrong with one song: `/fake/pretend` with `{"id": "in-1", "file": "file_damaged"}`, `file_changed` or `file_missing`. |
| `/fake/lose` | `{"what": "answer", "times": 1}` | The next requests under `/v1/browser/`, also `pair` and `session` but not `watch`, are carried out, but their answer is lost and the connection ends. With `request`, they are not carried out. A browser may send such a request again by itself: `times` says how many are lost. |
| `/fake/restart` | `{}` | With `"crash": true`, something that makes live sound quieter was not saved: every live line is `silent_after_crash`. The engine starts again: every connection is cut, players are stopped, live lines go on, `change` begins at 0, and a code is gone. Browsers stay paired, also one whose removal was not saved. |

To show a speaker that joins, send `"sync": "joining", "syncInSeconds": 4`, and four seconds later `"sync": "in_sync"`. The fake does not move on by itself. A crossfade begins when the new sound plays; until then, the old one stays. Pause and Stop by room follow the table in section 3 of the API text; nothing is slow here, so there is never a waiting `play`.

## Where it is not like the engine

- It checks no token: any one is a client of its own, and several connections with the same one are allowed. Without `--need-pairing`, `/v1/app` also takes a client without `Authorization` and one with `Origin`. So a forgotten token shows only at a real engine.
- Its 401 is not the closed form of [the app protocol](../../api/app-wire/README.md).
- Nothing is ever in `preparing`, so there is no `finding`, and nothing is slow.
- The next item of a list counts as `begun` 10 seconds before the end of the present one. The sleep timer stops the sound without a fade, except with `--real-fades`, where it stops 20 seconds later.
- Two made-up books, in `books`, with chapters of 20 minutes. Their places live only in memory, also over `/fake/restart`; the way back after a jump ends with a stop, unlike at the engine.
- A request for a room does not wait 2 seconds or 10 seconds anywhere, so `still_working` never comes over the network.
- Browsers: one address only, so `move` is always `move_not_possible` and `arrive` `code_not_valid`. All codes give the same right. Of the limits it holds the 4 streams, 32 tries for a code, 24 requests and 16 `browse` in any second; not the 4 requests at a time and not those for each address.
- `setupMissing` never comes.
- The page gets the same `Content-Security-Policy` as from the engine, so inline scripts and styles do not work here either.
- Not there yet: the setup of Cassist (section 12). Its operations are `unsupported_operation`, except those for addresses and notices.
- Lines, offers and folders (section 13) are made up and live only in memory. A kind called `synthetic_camera` has secrets; no engine has it. Nothing is opened, so no line ever has a `problem`. A folder that was added does not appear in `browse`. In `/srv`, the folder `closed` cannot be read and `many` has 450 folders; `/media/drive` does not answer.

A wrong request with a good `id` gets `invalid_request` or `unknown_field`, as at the engine. A wrong `id`, `type`, `watchAck` or `watchClose` ends the connection, and a message of more than 8 KiB does it with 1009. A client that reads nothing holds up the others for up to about 20 seconds. It serves no file or folder whose name begins with a dot.

## Tests

```sh
cd tools/fake-engine && python3 -m unittest test_fake_engine
```

A client that works with the fake is not yet proven with the real engine.
