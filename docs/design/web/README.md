# Web interface: design

`prototype/` is a clickable design with made-up data. It is no product code and makes no sound.

- Open it: serve the folder with any static server, then `?idea=a|b|c&world=empty|home|studio&theme=light|dark`.
- `node prototype/walk.mjs <puppeteer-core folder>` does the main tasks on phone and desktop.
- `node prototype/render.mjs <puppeteer-core folder> <output folder>` makes all pictures for the design gate.

| Idea | Main screen | Good for |
| --- | --- | --- |
| A, Rooms | One row for each room, with what plays there | Someone who thinks "music in the kitchen" |
| B, Connections | Sounds on the left, places on the right, lines between them | Someone who thinks in signals |
| C, Playing | One card for each sound, with its rooms on it | Someone who thinks "this song, where?" |

**Proposal: A as the main screen, with B as its own tab "Connections" for everything a router can do.** Both show the same routes.

The font is Atkinson Hyperlegible Next, SIL Open Font License 1.1, see `prototype/atkinson-next-LICENSE.txt`.
