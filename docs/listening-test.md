# Listening test

15 minutes with one Linux computer and a speaker. So far the player was only tested with a
virtual sound card, where it sent the right sound. How it sounds on a real one, only your
ears can tell: nobody has tried that yet.

You need a folder with at least three songs that you know well, each longer than two
minutes.

**Turn the volume down before you start.** A sound card can begin at full volume.

## 1. Install

This comes on top of the 15 minutes. You need 64-bit Debian 13. Debian 12 should work, but
nobody has heard a player installed there. Raspberry Pi OS 13 (64-bit) may work, but nobody
has tried it. On Ubuntu 24.04 and newer the player cannot be installed as the system comes.

**With the file that we give you** (`arm64` for a Raspberry Pi, `amd64` for a PC). Nothing
has to be built.

1. Add what it needs. The last line lets your account use the sound cards. **Then log out completely and in again.**

   ```sh
   sudo apt update
   sudo apt install --no-install-recommends python3 ffmpeg alsa-utils dbus-user-session
   sudo usermod -aG audio "$USER"
   ```

2. Go to the folder with the file. This must show the same long number that came with the file:

   ```sh
   sha256sum cassist-engine-*.tar
   ```

3. Unpack it and look for the short name of your sound card, for example `DAC` in `card 1: DAC [USB DAC]`:

   ```sh
   tar -xf cassist-engine-*.tar && cd cassist-engine-*/ && ./install check
   aplay -l
   ```

4. Put your music folder and the name of the card into this line. It is done when it says `is installed and healthy`.

   ```sh
   ./install install --library "/path/to/your/music" --device "plughw:CARD=DAC"
   ```

**Without that file,** follow [First install](first-install.md). It builds the player first.
On an ordinary PC, expect 5 to 10 minutes in all. A Raspberry Pi takes much longer; nobody
has measured it.

Then paste this line. It makes the commands below short, in this window only:

```sh
p() { ~/.local/bin/cassist-engine player "$@"; }
```

`p list` shows your folders. Put the name of one, just as it is shown, in place of `FOLDER`
below.

## 2. Listen

Do one row after the other, and tick what you hear. **Less than half a second between a
command and its effect is normal.** In rows 1, 2, 3, 4 and 10 up to a second is no fault
either, but please note it. If you are not sure, do the row again.

| | Type | It should sound like this | Yes | No |
| --- | --- | --- | --- | --- |
| 1 | `p play "FOLDER"`, and listen for a minute | The first song at the right speed, from both sides. No crackling, no gaps | ☐ | ☐ |
| 2 | `p next` | The second song from its first note. No click or crack | ☐ | ☐ |
| 3 | Wait 5 seconds, then `p previous` | The same song from its beginning (sooner than 3 seconds, it would go to the one before). No click | ☐ | ☐ |
| 4 | `p seek 60000` | The same song, one minute in. No click | ☐ | ☐ |
| 5 | `p pause` | Silence, without a click | ☐ | ☐ |
| 6 | `p resume` | It goes on where it stopped. No click | ☐ | ☐ |
| 7 | `p pause`, then `p seek 90000` | It stays silent | ☐ | ☐ |
| 8 | `p resume` | It goes on at one and a half minutes, with nothing of the old place before it | ☐ | ☐ |
| 9 | `p stop` | Silence, without a click | ☐ | ☐ |
| 10 | Wait one minute, then `p play "FOLDER"` | The very first note is there, not cut off | ☐ | ☐ |
| 11 | Let this song end by itself; meanwhile, read part 4 | The next one follows. No click | ☐ | ☐ |

If your speaker switches itself off when it is quiet, wait until it has, and do row 10
again. If the first note is missing, do `p stop` and `p play "FOLDER"` again at once. If it
is there now, the speaker or amplifier was probably asleep. Please note that too.

## 3. If you have Home Assistant (optional, not part of the 15 minutes)

Only if your version of the installer offers network control. If `lan on` says `not offered
yet`, leave this out. The [Home Assistant guide](home-assistant.md) says how to turn it on,
add Cassist and pair.

| | Do | It should be like this | Yes | No |
| --- | --- | --- | --- | --- |
| 12 | Choose a folder in Browse media and select Play | You hear it, and the title is right | ☐ | ☐ |
| 13 | Pause, resume, next, and move the position | As in rows 2 to 8 | ☐ | ☐ |

## 4. Tell us

For every "No": the number of the row, what you heard, and whether it came back when you did
it again. A click: quiet or loud? A delay: about how many seconds?

Also, please: which computer, which sound card, and how the speaker is connected (cable,
USB, HDMI).

**Do not send the output of `p list` or `p status`.** It shows the names of your music.

When you are done: `p stop`. To remove the player: `./install uninstall` in the folder that
you unpacked, or see [First install](first-install.md#remove-it). Your music stays.
