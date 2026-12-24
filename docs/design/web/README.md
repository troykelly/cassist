# Web interface: design

`prototype/` is a clickable design with made-up data. It is no product code and makes no sound.

- Open it: serve the folder with any static server, then `?world=none|empty|home|studio|names&theme=light|dark`. Also `fault=lost|full|joining|late|unsure|look` and `open=first|pair`.
- `node prototype/walk.mjs <puppeteer-core folder>` does the main tasks by clicking, on phone and desktop.
- `node prototype/render.mjs <puppeteer-core folder> <output folder>` makes the pictures for the design gate.

## Decisions to judge

1. **Rooms is the first screen:** one card for each thing that plays, with all its rooms, because Pause acts on all of them. Then the quiet rooms. The Android app does the same, with the same words.
   One card for each room was tried first and dropped: its Pause looked as if it were for one room only.
2. **Music in the kitchen is two taps:** "Choose music" beside the room, then the music.
3. **The filled button belongs to what plays.** A triangle is only where sound starts at once.
4. **Everything a router does is on its own page, Connections:** sounds, mixes and places. Tap a sound, then tap where it goes. A mix is a bus that can be used again; putting one mix into another is asked first. On a phone, lines appear only for what was tapped.
5. **The question before the tap says what ends, what goes on, and that it cannot be undone.** Undo is offered only where the engine can do it: after a move, a room switched off, and when live sound was replaced.
6. **Only `in_sync` gets a tick.** Joining is silent, "still getting in sync" can be heard, not known is said.
7. **The browser's warning is explained before it comes,** and a secure address of one's own can be set up later.

The words are those of the Android app.

## Not shown

Folders and albums in the music, removing sounds and mixes, repeat and shuffle, the list of paired browsers, translations, right-to-left. They come with the build, for gate 2.

The font is Atkinson Hyperlegible Next, SIL Open Font License 1.1, see `prototype/atkinson-next-LICENSE.txt`.
