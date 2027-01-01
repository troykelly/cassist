# Speaker program

> **For testing multicast sync.** This program receives Cassist's own multicast stream, so that
> playing in sync across computers can be tried and measured. It is not one of the
> [outputs that Cassist is for](README.md#binding-scope).

`cassist-engine speaker` plays the music of a [player](local-player.md#several-speakers)
on this Linux computer, at the time that the player names for each sample. Several
speakers do so independently of each other.

**How closely real speakers play together has not been measured.** The tests use
made-up cards and clocks. Do not take anything here as a promise of synchronous sound.

## Use

The player's computer sends, here from 192.168.1.20:

```sh
cassist-engine player serve --library /srv/music --ffmpeg /usr/bin/ffmpeg \
  --speakers 192.168.1.20:5004
```

Each speaker runs:

```sh
cassist-engine speaker --from 192.168.1.20:5004 \
  --aplay /usr/bin/aplay --device plughw:CARD=Device,DEV=0
```

**For now, do not run a speaker as the same user on a computer that keeps one of these
keys:** the key of a player with `--state`, or the Audiobookshelf key of
[`player source`](local-player.md#audiobookshelf). A speaker plays sound that anyone in the
network can forge. If its `aplay` were taken over that way, it could read such a key at a
moment when it is open.

Run the speaker on another computer instead. A separate Linux user on the same computer also
works by design, because only the player's own user can open these files. It has not been
tried. That user must be allowed to use the sound card, usually through the group `audio`,
and to run `cassist-engine` and `aplay`. It must not be `root`.

`aplay -L | grep '^plughw:'` lists the names. Others, such as `default`, are refused,
because the position of the card would then not be known. No other program can use the
card meanwhile. The speaker runs until it is ended, for example with Ctrl+C.

**If one speaker is always too late or too early,** correct it by ear. Amplifiers, televisions
and wireless boxes add delays that no clock can see. Add one of these to its command, with
0 to 200 milliseconds, and start it again:

- `--earlier 40` for a speaker that is heard 40 ms too late
- `--later 40` for one that is heard 40 ms too early

To find the number, play something with sharp drums, stand equally far from both speakers, and
change it in steps of 10 until they sound like one.

`--earlier` leaves less time for the network and for lost music. If a speaker needs more than
100, or gets gaps, use `--later` on all the other speakers instead. For a wireless box that
needs more than 200, use both.

It prints one word on standard error whenever this changes. A better word about the time
comes only after it has been true for 10 seconds, a worse one at once:

| Word | Meaning |
| --- | --- |
| `in_sync_within_5_ms` | It plays, and its time is wrong by at most 5 ms |
| `in_sync_within_10_ms` | The same with 10 ms |
| `playing_within_30_ms` | It plays, but its time can be wrong by up to 30 ms. In the same room as another speaker, this may echo |
| `waiting_for_player` | The card plays silence: there is no music, or the time is not known well enough |
| `output_unavailable` | `aplay` cannot be started, or this kernel uses memory pages of more than 16 KiB |
| `output_failed` | `aplay` ended, for example because the card is in use |
| `output_limits` | The [limits of `aplay`](local-player.md#limits-of-ffmpeg-and-aplay) cannot be set, so it was not started |
| `card_interrupted` | The card ran out of sound and began again |
| `card_position_unknown` | The kernel does not say where the card is |
| `card_rate_unsupported` | The card does not run at 48 kHz |

After the last six, it tries again every second. Two others end the program:
`speaker_unavailable` if the network to the player is not there, and `shift_refused` if
`--earlier` or `--later` is not a whole number from 0 to 200.

The speaker never starts `aplay` without its limits. If this system can never set them, it
stays silent and says `output_limits`. The advice for the player, to leave out `--state`,
does not apply here.

## How it works

1. It asks the player for [the time](../engine/shared-time.md) five times a second.
2. The card plays all the time, silence if there is nothing else. The speaker reads the
   position of the card from `/proc/asound` about 50 times a second, twice each time. So it knows when the next
   sample that it writes will be heard.
3. It writes the sample that is due at that moment. How fast a program or a card starts
   does not matter.
4. Two cards never run at exactly the same speed. The speaker compares what is due with
   what it is about to write, and reads the music up to 0.1 % faster or slower to make up
   for the difference. That is far too little to be heard as another pitch.
5. If packets are lost, the speaker asks the player to send them again, to it alone. Usually
   there is time for that before they are due. It asks for at most 50 packets a second, and
   for each at most three times.
6. What stays lost is 5 ms of silence for each packet, with a fade of 1.3 ms before and after it, which
   softens the click. Everything after it keeps its time.

## Limits

- **For now, not as the same user on a computer that keeps a pairing key or an Audiobookshelf
  key.** See [Use](#use) for the reason and for what to do instead.
- If the sound is more than 5 ms off, for example after the network was away, the speaker
  jumps to the right sample, which can be heard.
- The samples that reach the card are calculated between those of the file. They are not
  the same bits. Tones up to 20 kHz keep their level within 0.01 dB. Very loud music can go
  beyond the loudest possible value between two samples, and is cut off there. This is
  calculated. Nobody has listened to it yet.
- Some cards tell their position only in steps, for example once in 30 ms, or estimate it,
  as USB cards do. The sound can then be off by a few milliseconds.
- If the address of the player changes, start the speaker again with the new one. If only
  this computer gets another address, the speaker looks for the player again after about
  10 seconds without music.
- The position in `/proc/asound` ends at the card's driver. Delays after it, in the card,
  an amplifier or a wireless speaker, are unknown. [Correct them by ear](#use).
- The words about the time are a limit and not a guess: how far this speaker can be from
  the right moment. The few milliseconds by which a card can tell its position wrongly come
  on top. Two speakers can be as far apart as both of their limits together.
  Delays after the card's driver come on top.
- If packets take much longer in one direction than in the other, a speaker cannot notice
  which one it is. It then plays up to half the difference too early or too late, and its
  limit includes that.
- It goes silent when the time can be wrong by more than 25 ms: about 45 seconds after the
  last answer from the player. It begins again only below 20 ms, also after a pause in the
  music.
- Nothing is encrypted or authenticated. Anyone in the local network can listen and can
  forge the music or the time. Use it only in a network that you trust.
- The speaker uses one fixed profile: 240 frames in each packet. While the RTP
  timestamps stay inside 30 720 frames of the last one it kept, which is 640 ms of
  audio and not a promise about the wall clock, their sequence and timestamp have
  to move together by whole packets. That only keeps one stretch of this profile
  in order. It does not check who sent them. A first packet with a wrong sequence
  is that grid until a later timestamp is 640 ms of audio away. A separate rule
  forgets the stretch after 1 280 ms have elapsed since a packet was kept. Those
  later packets then begin again.
- `aplay` runs with [the same limits](local-player.md#limits-of-ffmpeg-and-aplay) as in the
  player. The speaker itself has all rights of the user who starts it, and reads what
  comes from the network.
