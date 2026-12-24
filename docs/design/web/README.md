# Web interface: design

`prototype/` is a clickable design with made-up data. It is no product code and makes no sound.

- Open it: serve the folder with any static server, then `?world=none|empty|home|two|studio|crowded|names&theme=light|dark`. Also `dir=rtl`, `fault=lost|lostact|full|joining|late|gone|waiting|restart|unsure|pending|look` and `open=first|pair`.
- `node prototype/walk.mjs <puppeteer-core folder> [seconds]` does the main tasks with real taps, on phone and desktop. A tap fails if something lies over the button. After each step it checks that every room is shown exactly once. It is first tried with one room taken out. Then it taps at random.
- `node prototype/render.mjs <puppeteer-core folder> <output folder>` makes the pictures, `contact.mjs` the sheets for the design gate.

## Decisions to judge

1. **Rooms is the first screen:** one card for each thing that plays, the music first, then its rooms, because Pause acts on all of them. Every room is there exactly once. A room with two sounds has a card of its own.
2. **Music in the kitchen is two taps:** "Choose music" beside the room, then the music.
3. **The filled button belongs to what plays.** A triangle is only where sound starts at once.
4. **Everything a router does is on its own page, Sources and mixes.** Tap a sound, then tap where it goes. Lines are quiet until something is chosen; then only its own lines are strong. A letter or number beside each name tells sounds apart, also without colour. A phone shows no lines: it shows the sound with "Goes to" and "More places".
5. **The question before the tap says what stops, what goes on, and what cannot come back.** Undo is in the open sheet or in the bar, and stays until the next change.
6. **Nothing is claimed before it is so:** "is joining", "will play there when it is back". Only `in_sync` gets a tick.
7. **The browser's warning is explained where it can be trusted:** in the terminal, in Home Assistant and in the app. Not on Cassist's own page, because whoever reads it is already past the warning.
8. **A finger changes a slider only sideways,** and from the value it has. A scroll or a tap changes nothing, so no room gets loud by accident.

The words are those of the Android app.

## Not shown

In a set of their own: paired devices, allowed addresses, networks at home, secure address, visibility in the network. The first release has no backup and no restore, so no page names them.
With the build, for gate 2: folders and albums, repeat and shuffle, slow loading, translations by a translator, a real screen reader.

The font is Atkinson Hyperlegible Next, SIL Open Font License 1.1, see `prototype/atkinson-next-LICENSE.txt`.
