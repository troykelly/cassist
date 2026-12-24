<!-- SPDX-License-Identifier: Apache-2.0 -->

# Fake engine

A made-up Cassist engine for people who write a client: the app, the web page, Home Assistant or another program. It keeps the rules of [the router API](../../api/router/README.md), but it plays nothing and knows no real device. Never use it as a server: it listens on this machine only and accepts any bearer token.

It needs Python and no packages. One of its tests also needs `openssl`, and is left out without it. It was tried on Linux only.

```sh
tools/fake-engine/server.py --port 8787 --page FOLDER --world home
```

The page and the API are on the same address: WebSocket at `/v1/app`, for a paired browser at `/v1/browser/app`, HTTP under `/v1/router/`, the page at `/`.

| Option | Meaning |
| --- | --- |
| `--world` | `empty`, `home` (5 outputs), `studio` (12 outputs) or `crowded` (200 outputs with long and foreign names) |
| `--right` | `view`, `control` or `setup` (left out): what every client may do |
| `--real-fades` | A fade and a crossfade take their time, and `gain`, `leftMs` and `fade` move with it. Without it, they are at their end at once. |
| `--need-pairing` | A browser pairs with the printed code, as in section 6 of the API text. It works once, for 5 minutes and 5 tries. Such a browser has only the WebSocket, not `/v1/router/`. |
| `--certificate` | A PEM file with a certificate and its key, for HTTPS |
| `--allow-origin` | Another address that a page may come from, for example a development server |

Pairing of browsers is still a proposal. Over plain HTTP the cookie is called `cassist` and is not `Secure`; with `--certificate` it is `__Host-cassist`, as in the text.

## Make something go wrong

Send these with `POST` and a JSON body. They are not part of the API.

| Path | Body | What happens |
| --- | --- | --- |
| `/fake/pretend` | `{"id": "out-kitchen", "available": false}` | The speaker is gone. Also `other_app`, `volume`, `sync` and `syncInSeconds`; for an input, `sending`. |
| `/fake/fail` | `{"code": "no_capacity"}` | The next request gets this error and changes nothing. |
| `/fake/disconnect` | `{}` | Every WebSocket is cut. |
| `/fake/resync` | `{}` | Every watch ends with `resync_required`. |
| `/fake/right` | `{"right": "view"}` | From now on, clients may only look. Every connection is cut, and a client learns its `right` when it begins again. |
| `/fake/code` | `{}` | Gives a new code for a browser. |
| `/fake/remove-sessions` | `{}` | Every paired browser is removed and cut. |
| `/fake/restart` | `{}` | The engine starts again: players are stopped, live lines go on. |

To show a speaker that joins, send `"sync": "joining", "syncInSeconds": 4`, and four seconds later `"sync": "in_sync"`. The fake does not move on by itself. A crossfade begins when the new sound plays; until then, the old one stays. Pause and Stop by room follow the table in section 3 of the API text; nothing is slow here, so there is never a waiting `play`.

## Where it is not like the engine

- It checks no token: any one is a client of its own, and several connections with the same one are allowed. Without `--need-pairing`, `/v1/app` also takes a client without `Authorization` and one with `Origin`. So a forgotten token shows only at a real engine.
- Its 401 is not the closed form of [the app protocol](../../api/app-wire/README.md).
- Nothing is ever in `preparing`, and nothing is slow.
- Not there yet: the setup of Cassist (section 12) and the way for browsers that is being decided.

A wrong request with a good `id` gets `invalid_request` or `unknown_field`, as at the engine. A wrong `id`, `type`, `watchAck` or `watchClose` ends the connection, and a message of more than 8 KiB does it with 1009. A client that reads nothing holds up the others for up to about 20 seconds. It serves no file or folder whose name begins with a dot.

## Tests

```sh
cd tools/fake-engine && python3 -m unittest test_fake_engine
```

A client that works with the fake is not yet proven with the real engine.
