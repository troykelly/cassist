# First install on Debian 13 or Raspberry Pi OS 13

> **A development tool, not the product.** Cassist is for [playing in sync across Google Cast,
> multicast and other network devices](README.md#binding-scope). This page is for people who
> work on it.

This puts cassist's player on one computer. It plays the music files in one folder through
one sound card. It does not change your music, open a port or need an account.

This way builds the player from the source, for people who want to try the newest state. Once
a version is on the [releases page](https://github.com/troykelly/cassist/releases),
[installing a release](private-install.md#from-a-release) is easier. Nothing updates by
itself.

**So far tried only on Debian 13 with a PC processor, in a virtual machine with a virtual
sound card.** Not with a real sound card, and not on a Raspberry Pi.

You need a 64-bit system, about 3 GB of free disk, a sound card and a folder with music. Log
in normally as the user who will play the music, not with `su` or `sudo`.

## 1. Add what it needs

```sh
sudo apt update
sudo apt install --no-install-recommends git python3 gcc libc6-dev ffmpeg alsa-utils dbus-user-session ca-certificates rustup
sudo usermod -aG audio "$USER"
```

If you already have `rustup`, leave that word out. If `apt` wants to **remove** something,
answer no and stop. The last line lets your account use the sound cards, microphones too.

**Restart the computer.** Logging out is not always enough for the last line. Then get Rust
and the source:

```sh
rustup toolchain install 1.100.0 --profile minimal
git clone https://github.com/troykelly/cassist.git ~/cassist
```

## 2. Install the player

```sh
aplay -l
```

Note the short name of your sound card after `card N:`, for example `DAC` in
`card 1: DAC [USB DAC]`. Put it and your music folder into the first two lines, and keep the
quotes:

```sh
MUSIC="/path/to/your/music"
CARD="DAC"
cd ~/cassist && tools/private-install/private_install.py install --library "$MUSIC" --device "plughw:CARD=$CARD"
```

If a name has `$`, `` ` ``, `"` or `\` in it, here or below, put a `\` in front of it. If it
has `!`, run `set +H` first.

It checks everything first, then builds the player. That took about a minute on a virtual
machine with 4 processors, and can take much longer on a small computer. It is done when it
says `is installed and healthy`.

## 3. Listen

**Turn the volume down first.** A sound card can start at full volume, and the player does
not change it. No volume knob on the speaker? Turn it down with `alsamixer -c DAC`, with your
card's name. If that shows no control either, do not play through this speaker.

```sh
~/.local/bin/cassist-engine player list
```

To look into a folder, or to play a file or a whole folder, copy its name as `list` shows it:

```sh
~/.local/bin/cassist-engine player play "FOLDER/FILE.flac"
```

To stop:

```sh
~/.local/bin/cassist-engine player stop
```

The [player's guide](local-player.md) has the other commands. The player starts when you log
in, and stops when your last login ends.

**You want to help?** The [listening test](listening-test.md) takes 15 minutes and says what to
listen for.

**Music on a USB drive:** before you take the drive out, stop the player, and then unmount
the drive:

```sh
systemctl --user stop cassist-player.service
```

When the drive is connected and mounted again, start it:

```sh
systemctl --user start cassist-player.service
```

## If something does not work

**Ask the installer.** It names each problem and what to do, and changes nothing:

```sh
cd ~/cassist && tools/private-install/private_install.py status
```

| You see | Do |
| --- | --- |
| `Not done:` and a list | Nothing was installed. The list says what is wrong |
| `no soundcards found` | Restart the computer. If it stays, the system sees no sound card |
| `is in use, so it was not tested` | Close the other program that uses the card, and install again |
| `plays through a sound server` | Use a `plughw:` device that it suggests |
| No sound, but no error | Check the volume, the cables and the name of the card |

**The service does not start, or cannot play.** The player runs shut in, to
[limit what a bad music file can do](private-install.md#what-the-service-may-do-and-what-it-may-not).
This tests whether that works on your computer. It takes about a
minute, plays nothing and removes itself:

```sh
cd ~/cassist && python3 -I -B tools/private-install/check_computer.py run
```

`RESULT: PASS` means that the protection works here. It does not test your sound card or your
music folder. Otherwise it says what failed. If it was
cut off, run it again with `undo` instead of `run`.

## Remove it

```sh
cd ~/cassist && tools/private-install/private_install.py uninstall
```

Your music stays. So does what you added in step 1. You can delete the folder `~/cassist`
yourself; keep it as long as the player is installed. More about the installer is in
[its guide](private-install.md).
