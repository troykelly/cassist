# Listening test

> **A development tool, not the product.** Cassist is for [playing in sync across Google Cast,
> multicast and other network devices](README.md#binding-scope). This page is for people who
> work on it.

15 minutes with one Linux computer and a speaker. Nobody has heard the player on a real sound
card yet.

You need 64-bit Debian 13 (Debian 12 and Raspberry Pi OS 13: untested), and at least three
songs that you know well, each longer than two minutes. They must be FLAC, MP3, M4A, AAC or
WAV, directly in one folder, not in folders inside it.

**Not Ubuntu:** the installer refuses it with its normal settings, also 24.04 and newer.

**Turn the volume down on the speaker or amplifier before you start.** A sound card can begin
at full volume.

## Install (not part of the 15 minutes)

**Player already installed?** Go on with [Listen](#listen).

You get a file from us, and a long number for it. Do all of this as your normal user, not
with `su`.

1. Add what the player needs. The last line lets your account use the sound cards.

   ```sh
   sudo apt update
   sudo apt install --no-install-recommends python3 ffmpeg alsa-utils dbus-user-session
   sudo usermod -aG audio "$USER"
   ```

   **Then restart the computer.**

2. Close every program that plays sound. Go to the folder with the file.
   This must show the number that you got:

   ```sh
   sha256sum cassist-engine-*.tar
   ```

3. Unpack it, and look for the short name of your sound card, for example `DAC` in
   `card 1: DAC [USB DAC]`:

   ```sh
   tar -xf cassist-engine-*.tar && cd cassist-engine-*/ && ./install check
   aplay -l
   ```

   The check should say `is complete and fits this computer`. Nothing is installed yet.

   Use a cable or USB output if you can. HDMI often needs a longer name: take the line that
   begins with `plughw:` and names your screen from `aplay -L`.

   No volume knob on the speaker? Turn it down with `alsamixer -c DAC`, with your card's name.
   If it shows `MM`, press M.

4. Put your music folder and the name of the card into this line:

   ```sh
   ./install install --library "/path/to/your/music" --device "plughw:CARD=DAC"
   ```

   If a name has `$`, `` ` ``, `"` or `\` in it, here or below, put a `\` in front of it. If it
   has `!`, run `set +H` first.

   It is done when it says `is installed and healthy` somewhere in what it prints. The rest is
   for later. If it says `Not done:`, the list says what to change.

   **Keep this folder:** you need it to check the player or to remove it.

**If you hear nothing later,** `./install status` in this folder says why. If you built the
player yourself, run `tools/private-install/private_install.py status` in `~/cassist`. Check
the volume and the cable too.

## Listen

Paste this line first, and again in every new window:

```sh
set +H
p() { ~/.local/bin/cassist-engine player "$@"; }
```

`p list` shows your folders. Put the name of one, just as it is shown, in place of `FOLDER`.
If the songs are directly in your music folder, use `p play .` instead.

The player starts at half its volume. If that is too quiet, type `p volume 70`, or up to 100.

Tick Yes only if everything in the row is true. A delay of up to one second is fine: tick Yes,
and note it if you noticed it.

| | Type | It should sound like this | Yes | No |
| --- | --- | --- | --- | --- |
| 1 | `p play "FOLDER"`, and listen for a minute | The first song at the right speed, from both sides. No crackling, no gaps | ☐ | ☐ |
| 2 | `p next` | The second song from its first note. No click | ☐ | ☐ |
| 3 | Wait 5 seconds, then `p previous` | The second song again from its beginning. No click | ☐ | ☐ |
| 4 | `p seek 60000` | The same song, one minute in. No click | ☐ | ☐ |
| 5 | `p pause` | Silence, without a click | ☐ | ☐ |
| 6 | `p resume` | It goes on where it stopped. No click | ☐ | ☐ |
| 7 | `p pause`, then `p seek 90000` | It stays silent | ☐ | ☐ |
| 8 | `p resume` | It goes on at one and a half minutes, with no short piece of the old place first | ☐ | ☐ |
| 9 | `p stop` | Silence, without a click | ☐ | ☐ |
| 10 | Wait one minute, then `p play "FOLDER"` | The very first note is there, not cut off | ☐ | ☐ |
| 11 | Let this song end by itself | The next one follows at once. No click. (With MP3, M4A or AAC, a tiny gap is no fault, nor is a silence that belongs to the songs) | ☐ | ☐ |
| 12 | Only if Home Assistant is already connected to this player: play a folder in Browse media, pause, next | It sounds the same, and the title is right. Best with Home Assistant on another computer | ☐ | ☐ |

If your speaker switches itself off when it is quiet, wait until it has, and do row 10 again.
If the first note is missing, do `p stop` and row 10 again at once, and note whether it is
there now.

## Tell us

Send the ticked page to the person who asked you. If nobody did, open an
[issue](https://github.com/troykelly/cassist/issues): everyone can read it. For every No, say
what you heard, and whether it came back when you did it again. For row 12, say if Home
Assistant ran on another computer, and what you saw there: nobody has tried that yet.

Also say which computer and sound card you have, and how the speaker is connected (cable, USB,
HDMI). If the install failed, send its message, without the names of your folders. **Do not
send what `p list` or `p status` shows:** it names your music.

To remove the player: `./install uninstall` in the folder that you unpacked, or see
[First install](first-install.md#remove-it). Your music stays.

Without a file from us, you can build the player yourself: see [First install](first-install.md).
To connect Home Assistant, see [its guide](home-assistant.md); that takes much longer than this
test.
