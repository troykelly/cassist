# Local music player

> **A development tool, not the product.** Cassist is for [playing in sync across Google Cast,
> multicast and other network devices](README.md#binding-scope). This page is for people who
> work on it.

A private command-line player for one Linux user. It plays files from one local
directory through one ALSA device, or [sends them to speakers](#several-speakers).
With a sound card, it needs no account, app or network. Other devices can control it only if
you turn that on and [pair them](#pairing-devices).

## Use

Start the server. It stays in the foreground until SIGTERM, SIGINT or SIGHUP:

```sh
cassist-engine player serve --library /srv/music --device default \
  --ffmpeg /usr/bin/ffmpeg --aplay /usr/bin/aplay
```

Then control it from another shell as the same user:

```sh
cassist-engine player list                  # the library root
cassist-engine player list albums/first     # one directory
cassist-engine player play albums/first/01.flac
cassist-engine player play albums/first     # the files in one folder, in order
cassist-engine player play .                # the files in the library root
cassist-engine player next
cassist-engine player previous
cassist-engine player pause
cassist-engine player resume
cassist-engine player seek 90000            # milliseconds from the start
cassist-engine player volume 40             # 0 to 100, heard after about 0.3 seconds
cassist-engine player sleep 60000           # silence after 60 s of programme time
cassist-engine player cancelsleep 17        # the number that sleep printed
cassist-engine player repeat all            # the folder; or: one, off
cassist-engine player shuffle on            # or: off
cassist-engine player stop
cassist-engine player status
```

With several speakers, a new volume is heard after a little more than half a second. The volume
applies to everything that is played, and stays after an update or a restart of the player. With
network control on, it also stays after a restart of the computer. Without it, the volume is
forgotten then, and also after you log out, unless your services go on then. The volume of the
sound card is not touched.

A player whose volume nobody has set starts at 50. Only 100 leaves the sound exactly as it is in
the file. If the player does not know the volume that you had set, it starts at 35, and `status`
says so until you set the volume. That happens if its file is damaged, if the disk is missing or too
slow, or if you turned network control off again and then restarted the computer. 35 is quiet, but
not silent. The volume you had set is not overwritten, and counts again at the next start that can
read it. Both numbers are only for the player's own volume: Cassist never raises the volume of a
device by itself.

`sleep MILLISECONDS` is a raw engine command: `cassist-engine player sleep`.
It fades the playback that is active when the command is accepted. The count is
programme time from the session frontier at acceptance, not wall time and not a
position in the file. Every published render moves that frontier, including
device silence while paused or while the decoder is behind. A pause long enough
for that silence to pass the deadline therefore expires the timer. A wait that
publishes nothing, such as the wait before the first sound, does not. The fade
is 20 ms (960 frames at 48 kHz) and must fit before the deadline. A delay under
20 ms, or one that does not fit in programme frames, is `sleep_refused` and
leaves any timer already accepted. `schedule` replaces the previous plan only
after the new deadline is valid. Nothing playing, including a failed playback
that still shows its instance, is `not_playing`. On success the command prints
one line, the timer generation from that same completion. No other command adds
the field. `next`, `previous`, repeat and an automatic advance keep the timer.
An explicit play, play of a folder, stop, or a playback that fails cancels it
before that playback is discarded.
`cancelsleep GENERATION` is the same raw command. It cancels that generation
only while that playback is still active. A cancel during the fade restores
unity over the same 20 ms, from the gain already reached. Another sleep is
accepted during that recovery when its fade starts at or after the recovery
ends. Immediately after a cancel in the fade, that is 40 ms. Once the
deadline has closed the session, that generation cannot be armed again. Another playback,
a stop, a failure, or another generation is `not_playing`, `sleep_stale` or
`track_changed` and does not schedule anything else. There is no installer
wrapper and no network command.

Exit status 0 means the server accepted the command. It does not mean the file
decoded or that sound was produced: check `status`. Otherwise the client exits
non-zero and prints one short error category, such as `not_found`,
`path_refused`, `unsupported_type` or `not_running`.

`status` prints one JSON object:

| Field | Meaning |
| --- | --- |
| `state` | `stopped`, `playing`, `paused` or `failed` |
| `track` | Path relative to the library, or null |
| `renderedPositionMs` | Position in the audio the engine has rendered |
| `volume` | Only if it is not 100 |
| `volumeUnread` | `true`, only if the player does not know the volume that was set, until somebody sets one |
| `repeat` | `all` or `one`, only if it is on |
| `shuffle` | `true`, only if it is on |
| `error` | Error category, or null |
| `presentation` | Always `unknown` |
| `trackInstance` | Number of this playback, never used twice while the server runs |
| `durationMs` | [Length](#length) the file states, or null if unknown or not yet read |
| `title`, `artist`, `album` | What the file itself says, or for a copy from [Audiobookshelf](#audiobookshelf) the title of the book or episode as well, each at most 255 bytes long. Left out if it says nothing, and until it is read, a moment after the start. A raw AAC file can have them too |
| `queuePosition` | Place of `track` in the folder being played, from 1 |
| `queueLength` | Number of files in that folder's queue |
| `queueTruncated` | `true` if the folder holds more than the queue |
| `skippedTracks` | Number of files in the folder that could not be played |
| `lastSkipped` | Of those, the one tried last: its `track` and `error` |
| `sourceCache` | `unavailable`, only if the folder after [`--source-cache`](#source-service) could not be used when it was last needed. Music plays all the same |
| `source` | `source_user_refused`, only if `CASSIST_SOURCE_USER` or `CASSIST_SOURCE_SOCKET` makes no sense. The [service for books](#source-service) is not asked then. Or `source_other_version`, if that service last gave an answer that only a newer player can read. Books and music servers are not available then until the next version. Music plays all the same |
| `lan` | [Network control](#pairing-devices), if it is on: its `state` (`starting`, `running` or `failed`), and the `reason` and `address` if known. `running` with the `reason` `home_network_unknown` means that only this computer gets in for now, because the player cannot read its network |

All fields from `queuePosition` on are absent when they do not apply. The queue fields are absent for a
single file. `trackInstance` changes whenever a file starts, even the same one again.
Pause, resume and seek keep it. After a folder ends, the two skip fields stay until the next `play` or
`stop`.

`list` prints one sorted entry per line, relative to the library root, with `/`
after directories. It shows directories and `flac`, `mp3`, `m4a`, `m4b`, `aac` and `wav`
files. One request reads one directory, examines at most 16,384 entries and prints
at most 1,024. If either limit applies, it prints `list_truncated` on standard
error. When the first limit applies, the entries shown are an arbitrary part of the
directory. Entries whose names are not UTF-8, are longer than 255 bytes, or contain
control or text-direction characters, are not shown or playable. Some network shares
allow names over 255 bytes, for example 90 Chinese characters. If any entry is left
out, standard error says how many and why, in a line that begins with
`unsupported_names`.

### Pairing devices

With network control on, the player's `serve` command has the options `--state` and
`--lan-address`. The [installer](private-install.md#network-control) sets this up with its
command `lan on`; that is the recommended way, because its service protects the key better.
You can then pair a device, such as Home Assistant, that may control the player or only view
it.

**Turn this on only in your home network, and play only files from sources that you trust.**
Never forward the port in your router. The player keeps a private key and the list of paired
devices in its state folder; whoever has the key can pretend to be your player. `ffmpeg`, which
reads your music files, and `aplay`, which plays the sound, run
[with limits](#limits-of-ffmpeg-and-aplay) that keep them away from the key. Any other program
that you run can read it. If you think that somebody has the key,
[make a new one](#if-the-key-may-be-known-to-others).

Only one player can run for your user. If you start one by hand, stop the installer's service
first: `systemctl --user stop cassist-player`

Network control needs a sound card that the player uses directly, or
[speakers on the network](#several-speakers). For a card, list the names, and choose one that begins with `plughw:`:

```sh
aplay -L | grep '^plughw:'
```

If the list is empty, run `aplay -l`. A line such as `card 0: Device [...], device 0: ...`
means that the name is `plughw:CARD=Device,DEV=0`. If that list is empty too, this computer
has no card that network control can use.

Then make a private folder once, and start the player with two more options. In the command
below, replace `plughw:CARD=Device,DEV=0` with the whole name from your list:

```sh
mkdir -m 700 -p "$HOME/cassist-state"
cassist-engine player serve --library /srv/music --device plughw:CARD=Device,DEV=0 \
  --ffmpeg /usr/bin/ffmpeg --aplay /usr/bin/aplay \
  --state "$HOME/cassist-state" --lan-address 192.168.1.20:8443
```

Other programs cannot use that card while the player plays.

If you used `default` or a sound server until now,
[network control goes off with this version](#if-you-used-default-or-a-sound-server).

With `[::]:8443` instead, the player listens on all addresses of this computer and follows
them when they change. It then lets in only this computer and devices in your home network
([who counts](../engine/lan-service.md#on-every-address)). It must run in the computer's own
network, not in that of a container. This is only for a player that you start by hand: the
installer's service cannot see the network cards, so it would let in nobody else.

**If a network bridge of this computer has a VPN in it:** with OpenVPN's `tap` or ZeroTier,
everybody in that VPN can reach the player as if at home, but still needs a pairing. A bridge with
another kind of tunnel in it stays closed for all devices, and `status` says so.

**If `status` says `no_home_network`:** the player knows the network of this computer, but none
of it is a home. So nobody else can connect. What to do depends on where it runs:

- **In a container:** let the container use the network of its computer, with Docker for example
  `--network host`. If it must keep a network of its own, name the one address that your devices
  use, such as `--lan-address 10.0.3.5:8443`. Neither was tried in a real LXC container.
- **Only a VPN, virtual machines or a mobile connection:** connect the computer to your home
  network, by cable or Wi-Fi. If your devices reach it only through your own VPN, name its
  address in the VPN in the same way.
- **On a rented server:** Cassist is made for a computer in your home. Do not open it to the
  Internet.

With one named address, the player lets in everybody who can reach that address, so never do this
with one that strangers reach. If the address changes, start the player with the new one.

Use this computer's own private address, and a port from 1024 up. `ip -4 address` lists
its addresses.

Run these as the user who started the player:

```sh
cassist-engine player pair                  # a code for a device that may control
cassist-engine player pair --view-only      # a code for a device that may only view
cassist-engine player pair --setup          # a code for a device that may change everything
cassist-engine player pair --browser        # a short code for a web browser
cassist-engine player paired                # the list of pairings
cassist-engine player unpair 3              # remove the pairing with ID 3
```

They print sentences instead of short error categories. The answer goes to standard
output, and anything that went wrong to standard error with a non-zero exit status. A
closed standard output, as with `>&-` in a shell, is not noticed: nothing is shown.

`pair` prints the address and one code. All values here are made up:

```text
A device that you pair sees the names of your music folders and files, and the
title, artist and album in each file that plays. If you connected a
music server, it also sees the titles there.
It can also control the player.
A pairing ends after about 90 days without use.

Enter this address on the device:

https://192.168.1.20:8443

Then enter this code. It is one code, even if it fills several lines:

EXAMPLE-ONLY-a-real-code-has-about-220-characters

The code works once, within 5 minutes. Do not share it with anyone else.
```

With `--view-only`, it says `It cannot control the player.` With `--setup`, the device can
also change the setup, pair other devices and remove them, so give that code only to your
own. A browser gets a short code such as `AB2C-D3EF`; `--view-only` or `--setup` can follow
`--browser`. A new browser code ends the one before it.

All devices at home together can try 32 browser codes a second. If one of them does nothing
but try, other browsers are told `Too many requests` for that time, and their code stays
valid. A browser on the music computer itself is not affected.

The code is
shown once and cannot be shown again. Run `pair` again for another one. It is kept out
of errors and of the player's messages, but your terminal may keep what it showed.

`pair` works whatever the date and time of this computer are. Before the code, it says if the
player has no record of an earlier pairing. That is normal the first time.
Later, it can mean that the state folder is missing or empty.

`paired` lists the pairings, newest first:

```text
Pairings, newest first:

ID  Access     Paired                           Last used        Ends
12  control    5 minutes ago (2026-12-22 UTC)   in the last day  in 89 days
3   view only  21 days ago (2026-12-01 UTC)     18 days ago      in 71 days

A pairing ends after about 90 days without use. Of a time in which the player is
off, at most 7 days count. The dates are as far as known: they are wrong if the
clock of this computer was wrong then.
A lost device keeps its access until you remove it.

ID 12 was paired with the newest code.
To remove a pairing, use its ID. For ID 12, run:
cassist-engine player unpair 12
```

**A pairing stays valid while the device uses it.** It ends after about 90 days without use, or
at once when you remove it. A device that stays connected uses it all the time. The player counts
the time that it runs, and at most 7 days of each time that it was off or that the computer slept.
It does not go by the date, so a wrong clock ends no pairing and stops no new one.

**A lost phone keeps its access until you remove it,** or until it was not used for about 90 days.
Because a long time off counts as 7 days, a lost phone can still get in after the player was off
for months. So remove it: `cassist-engine player paired` shows the devices, and
`cassist-engine player unpair ID` removes one.

Look at the list now and then. A device that you no longer use, or do not know, keeps its access
for as long as something uses its pairing. Remove it. `Last used` helps, but an old date does not
prove that a device is not used: `Ends` does. It starts at about 90 days again with each use.

Below the list it names problems, such as a full disk, and devices that you removed while the
disk could not save that. The dates are in UTC, so near midnight they can differ from yours by
one day. They are as far as known: `in the future` means that this computer's clock was ahead
then, or is behind now, and `unknown` that it was not set or not yet known to be right. While the
clock is not known to be right, uses count, but `Last used` keeps its old date. After a power
cut, both can be up to about a week behind. A pairing that has ended leaves the list.

If the player was off for more than 7 days by the clock, the list says since when, for a month.
If you did not switch it off that long, somebody may have put back an old copy of its folder: look
whether a device is in the list that you had removed.

A pairing keeps its ID, and no other pairing gets it while the saved pairings exist.
IDs start again after the state folder is emptied or an older copy of it is restored.

`unpair` removes one pairing at once:

```text
Pairing 3 (view only, paired 21 days ago, 2026-12-01 UTC) is removed.
This is saved.
```

It exits 0 only if the removal is saved. Otherwise the device is removed for now, but
may be paired again after the player restarts:

```text
Pairing 3 (view only, paired 21 days ago, 2026-12-01 UTC) is removed.
But this is not saved. If the player restarts, the device may be paired again.
Run this again:
cassist-engine player unpair 3
If that does not help, this shows more: cassist-engine player paired
```

Repeating it is safe. It then says `No device is paired with ID 3.` and saves again.
An ID that was never used gives:

```text
There is no pairing with this ID. Nothing was removed.
To see the pairings, run: cassist-engine player paired
```

If the commands cannot work, they say why and what to do. The most common answers:

```text
No player is running for this user.
Start the player, or run this as the user who started it.
```

```text
Network control of this player is off, so it cannot be used from other devices.
With the installer, turn it on with its command "lan on --address ADDRESS".
Otherwise start the player with the options --state FOLDER and
--lan-address ADDRESS:PORT. If it has --lan-listener none, leave that out.
Its --device must begin with plughw:. With --speakers, it needs no --device.
```

```text
Network control of this player is still starting.
Wait a few seconds. Then run this again.
```

```text
Network control of this player is not running.
Another program uses the player's port.
Stop that program.
The player tries again by itself. To check, run: cassist-engine player status
```

```text
There is no free place for another device: 32 are paired.
Remove one first. To see them, run: cassist-engine player paired
```

While network control runs, `status` also prints the SHA-256 fingerprint of the player's
certificate, as browsers show it. The player makes a new certificate about every 600 days, and
the fingerprint changes then. The key stays the same, so paired devices notice nothing.

Keep this computer's address the same, for example with a reservation in your router. If
it changes, start the player with the new one; with the installer, run
`lan on --address NEW`. All pairings stay valid, because they belong to the player's key and
not to its address. But no device follows by itself.
Enter the new address on each one that lets you change it, and pair the others again. In
Home Assistant, that is **Reconfigure** with a new code. Each new code makes another
pairing, so remove the old one with `unpair` afterwards.

After an address change, `paired` shows a note about it until the player stops. No later
start repeats it, and it can be missing if a start was interrupted or failed.

If you use the installer, only its own `status` notices that this computer has lost its address.
`cassist-engine player status` still says that network control is on.

If somebody has copied the player's key, only a new key helps. Waiting does not, although the
certificate has an end: paired devices look at the key and not at the dates.

Never run two players with copies of the same state folder. They have the same key, so a
device cannot tell them apart, and a device that you remove from one stays paired with the
other.

Some messages ask you to begin a new list of pairings. Every device must then be paired
again, and IDs start at 1 again. Stop the player itself, which `player stop` does not
do: press Ctrl+C where `serve` runs, or use `systemctl --user stop cassist-player` for
the installer's service. Rename the folder `pairings` in its state folder, and close the state
folder again. Then start the player, for that service with
`systemctl --user start cassist-player`. With the state folder from the example above:

```sh
chmod 700 "$HOME/cassist-state"
mv -T "$HOME/cassist-state/pairings" "$HOME/cassist-state/pairings-old"
chmod 400 "$HOME/cassist-state"
```

With the installer's service, the state folder is `~/.local/state/cassist-player`, or
`cassist-player` below `XDG_STATE_HOME` if you set that.

If `pairings-old` already exists, use another unused name. Change nothing else in the
state folder. Its folder `identity` holds the player's key.

The player closes its state folder (mode 0400) and leaves it so when it stops. Then not
even your own programs can look inside. To change something in it,
stop the player and run `chmod 700` on the folder first. Then any program of yours can read
the key, until the next start with `--state` closes the folder again. Do not start the player
without `--state` in between. A backup program saves the closed folder empty. Never run `chmod` on it while the player runs: network control then
ends until the next start. The player closes the folder again when it starts.

If it cannot close the folder, network control stays off. This happens as root, on a disk
without file modes, and on network drives. `status` says which it is. If the player cannot
even close it again, the music still plays, and a damaged music file could then reach the
key.

At its start, the player also looks whether another program of yours, such as a terminal, is
inside the folder. This matters for a player that you start by hand: network control then
stays off until the next start. The installed service runs apart from your other programs, so
one of them inside the folder is no danger there and changes nothing.

The look can take up to 10 seconds if the computer is very busy, and only then does the music
wait for it. If that is not enough, network control stays off, and `status` says so: start the
player again when the computer is calm. Once your music folder has been opened, every command
answers that the player is starting, until it is ready. Before that, for example while a network
drive or a sleeping disk does not answer, a command still says that no player is running.

A version of the player from before this change refuses a closed folder with
`identity_unsafe_directory`: run `chmod 700` before you go back to it. That version runs
`ffmpeg` without limits, so treat the key as exposed from then on.

If the disk hangs in the very moment in which the player has the folder open at its start,
the music waits until it answers. This protects the key. In all other cases, a problem
with the folder does not hold up the music for more than about 35 seconds.

A helper program that a damaged music file took over could outlive the player. So every
helper keeps two locks: one on the state folder, and one on the folder `helpers` beside the
player's socket. While any of them is left, the next player does not open the state folder,
and says `state_directory_not_ready`. The second lock is for a disk that is too slow to give
the first one. It does not help if you delete `helpers` or start the next player with
another `XDG_RUNTIME_DIR`. If it cannot be made, network control stays off and says
`lan_lock_unavailable`. A player without `--state` gives its helpers the second lock too. They
have no limits, so one that was taken over could remove it: restart the computer after such a
start, before you turn network control on.

#### If the disk dies

Cassist has no backup yet. If the disk with the state folder dies, set Cassist up anew: the player
then has a new key, and every device must be paired again. `player backup` and `player restore`
only say that. A backup file from an earlier version stays where it is.

If you copy the folder yourself, with the player stopped, **the copy holds the player's secret
key.** Whoever can read it can pretend to be your player. A copy that you put back also brings back
every device that you removed since, with all its rights: check the list and remove it again.

#### If you used `default` or a sound server

Network control then goes off with this version, and `status` says `lan_sound_not_direct`. The
music goes on. To stay with that device, change nothing. To use network control,
[make a new key](#if-the-key-may-be-known-to-others), and use a `plughw:` device: with the
installer, run `install` with your music folder and that device after `lan off`. By hand, start
the player with it.

#### Limits of ffmpeg and aplay

With `--state`, both run with limits, `aplay` only with a `--device` that begins with
`plughw:`. Network control needs such a device, or `--speakers`.

- **`ffmpeg`** can read files and decode, but not write, use the network, start programs, or
  reach the player.
- **`aplay`** can use the sound card, but not use the network, start programs, or reach the
  player. It can still change existing files of your user, because a sound card is opened in
  the same way. The installed service makes your home folder read-only against that. It can
  also record from a microphone on this computer.

If the limits for `aplay` cannot be set, there is no sound, and `status` says `output_limits`.
Start the player again. If that does not help and you start it by hand, start it without
`--state`, `--lan-address` and `--lan-listener`: then neither program has limits, and both could
read a key that is there.

**What was tried with `aplay`:** version 1.2.14 on Debian 13, x86-64, with ALSA's virtual
loopback card, also while ALSA converted the sound. Nothing was refused. **Not tried:** any
physical sound card, USB, HDMI, a Raspberry Pi, and version 1.2.8 of Debian 12, whose source
needs the same calls. A rare card that takes each channel by itself and cannot be mapped into
memory stays silent.

At its start, the player tries out the limits of `ffmpeg` with its own samples of silence. If
the computer is too busy for that, `status` says `lan_helpers_slow`. The music plays, and the
player tries again by itself, with pauses that grow to a minute. Network control starts once
that has worked. If you give the player itself the lowest priority, these later trials can cause
a short silence in the music. If the computer is so busy that the start itself runs out of time,
`status` says `state_directory_not_ready`, and network control stays off until the next start. It
also stays off until the next start if `ffmpeg` fails or cannot be started, or if the player
cannot be sure that the programs of this trial have ended, which can happen on a very busy
computer: `lan_helpers_unclear`. `ffmpeg` keeps its limits all the same, because a program that a
music file took over could make the trial fail on purpose. If `ffmpeg` really does not work with
them, tracks fail with `decoder_limits`. Then use the `ffmpeg` of your distribution.

The limits of `ffmpeg` are tested automatically with that of Ubuntu 24.04, on 64-bit ARM and
x86-64, and were tried by hand with that of Debian 13 on 64-bit ARM. They have not been tested
with a real `ffmpeg` on Debian 12, on Debian 13 on x86-64, or on Raspberry Pi OS.

To see whether both programs really get their limits on this computer, run this. It needs no
running player, no key and no sound card, and changes nothing:

```sh
cassist-engine player capabilities
```

It prints one line and ends with exit code 0:

```json
{"schema":2,"lanListener":true,"helperLimits":{"decoder":true,"output":true}}
```

| Key | `true` means |
| --- | --- |
| `lanListener` | This engine knows the option `--lan-listener`, with `systemd` and with `none` |
| `helperLimits.decoder` | A program started just now with the limits of `ffmpeg` really had them |
| `helperLimits.output` | The same with the limits of `aplay` |

`false` also means that it could not be tried, or took longer than 4 seconds: then run it once
more. It does not start `ffmpeg` or `aplay`, so it does not show that they work with their
limits. Other programs may rely on exactly these keys: any change gets another `schema`. In
`schema` 1, `lanListener` said nothing about `none`.

**To keep the limits without network control,** start the player with `--state` and
`--lan-listener none`, and without `--lan-address`. It opens no port, makes no key, and keeps a
state folder with a key closed. The installer's `lan off` does this if it can. `status` mentions
network control then only if the key may be in reach, with the state `off` and the reason.

In two cases music plays without all limits although `--state` is given. Network control is off
in both, and `status` names them:

- `lan_helpers_not_protected`: neither program has limits, because this system can never limit
  one. That is any processor other than 64-bit ARM and x86-64, or a kernel or container that
  refuses such a filter. If the player cannot close a state folder with a key there either, no
  music plays, and `status` says `lan_key_unprotected` and how to get music back.
- `lan_sound_not_direct`: `aplay` has none, because the device does not begin with `plughw:`.

A damaged music file could then read a key that is there. So
[make a new key](#if-the-key-may-be-known-to-others) before you use network control again.

Network control works only if the player uses a sound card directly, with a `--device`
that begins with `plughw:`, or [sends to speakers](#several-speakers). With PulseAudio, PipeWire or `default` it stays off and says
`lan_sound_not_direct`, because a sound server can start programs without these limits.

These limits do not keep `ffmpeg` from reading your other files. If you start the player
by hand, that includes the terminal in which `pair` shows a code. The command `pair` closes
its memory to other programs, which makes a code harder to read there, not impossible. What
it reads can only leave as sound. **With `--speakers`, that sound goes through your local
network unencrypted.** A music file that takes over `ffmpeg` could send your other files
to any computer there this way.

An older version of the player, for example after a rollback, accepts the pairings only
at the address that was saved last. At any other one, its network control does not
start, and it says `pairing_store_other_identity` or that the pairings belong to another
address.

Network control never holds up the music. If it fails, the player plays on, says why in
`status` and in its log, and tries again by itself if waiting can help. With network
control on, core dumps of the player and debugging it as the same user are off, because
its memory holds the private key.

With network control on, `status` prints its JSON line as always, and then on standard
error the state of network control in words, for example:

```text
Network control of this player is on.
Its address is:
https://192.168.1.20:8443
```

#### If the key may be known to others

Make a new key if somebody may have copied the state folder, if a music file seems to have done
something on your computer, or if `ffmpeg` or `aplay` ran without limits while there was a key.
Delete a suspicious file first, and restart the computer.

With the installer, run its command `lan off`, then:

```sh
systemctl --user stop cassist-player
mv -T ~/.local/state/cassist-player ~/.local/state/cassist-player-old
systemctl --user start cassist-player
```

Then run `lan on --address ADDRESS`. If you set `XDG_STATE_HOME`, the folder is there instead.

If you start the player by hand, stop it with Ctrl+C. With the example above, run this, and
start the player again with `--state` and `--lan-address`:

```sh
mv -T "$HOME/cassist-state" "$HOME/cassist-state-old"
mkdir -m 700 "$HOME/cassist-state"
```

If the name with `-old` already exists, use another one. On each device, remove the player
first, then pair it again: until then, the device trusts the old key. In Home Assistant, check
your automations and dashboards afterwards. Do not use the old folder or a backup of it again.

The new folder does not have the old volume, so it can be 50 again: set it before you play music.

### Several speakers

This is for the same music on several speakers at the same time. Each speaker runs the
[speaker program](speaker.md). How closely real speakers play together has not been
measured.

`--speakers` replaces `--device` and `--aplay`. It names this computer's own private IPv4
address and a port from 1024 to 65534:

```sh
cassist-engine player serve --library /srv/music --ffmpeg /usr/bin/ffmpeg \
  --speakers 192.168.1.20:5004
```

The player then plays nothing itself. It sends:

- **The music** by multicast from that port to `239.255.67.83`, the same port: RTP, L16
  stereo at 48 kHz, 5 ms in each packet, payload type 96, about 1.6 Mbit/s. Each packet
  leaves about half a second before it is due. It does not pass a router.
- **Answers about [the time](../engine/shared-time.md)** from the next port, here 5005.
  They tell a speaker when each sample is due. From there, the player also sends lost
  packets again to a speaker that asks: at most about as much as the music itself, for all
  speakers together.

While the player runs, it is one stream: `pause`, `seek`, `next` and the next file change
only its content. Up to half a second that was already sent is still heard after a command
(with `--later` on a speaker, by that much longer),
and `status` runs ahead of the sound by as much. Two seconds after the music ends, the
player sends nothing until it plays again.

What to know before you turn it on:

- **Everyone in your local network can listen**, and can forge music or time for the
  speakers. Nothing is encrypted. Use it only in a network that you trust.
- **For now, do not run a speaker as the same user on this computer** if the player uses
  `--state`, or if [`player source`](#audiobookshelf) has an Audiobookshelf key here. The
  speaker's `aplay` plays sound that anyone in the network can forge. If it were taken over,
  it could read these keys at a moment when they are open. [What to do instead](speaker.md#use).
- **A music file that takes over `ffmpeg` could send your other files to everyone in the
  network, as sound.** The limits that come with `--state` do not prevent that. Play only
  files from sources that you trust.
- Strangers in the network cannot control the player this way. It looks for at most eight
  questions every 5 ms and answers none with more than it was asked, except that it sends lost music again. Music goes first. But
  many questions of a stranger can keep your speakers from getting an answer.
- A firewall on this computer must let UDP in on the second port.
- A paused player goes on sending silence.
- The player starts no `aplay` then, so what is said about `aplay` and the key does not
  apply.
- If the network fails, the player goes on and the packets are lost.
- If the address does not belong to this computer, or a port is taken, the player does
  not start: `speakers_unavailable`.
- Many Wi-Fi networks handle multicast badly. Use a wired network.
- The installer does not offer this yet.

### Different versions

Use the client of the same version as the running server. An older client refuses
fields it does not know, so its `status` fails with `invalid_response` while a track
is shown, although the player is fine. With network control on, it always fails, and so
do `pair`, `paired` and `unpair`. Its other commands still work.

The [private installer](private-install.md) can meet this after an interrupted
upgrade: it asks with the old client while the new server may already run, and then
its `status` can wrongly say that the player is not healthy. Run the command that
its `status` names to finish or undo the upgrade. Nothing needs to be uninstalled. To
check the player first, run `player stop`, which ends the music, and then the
installer's `status` again. It should no longer call the player unhealthy, but it
still fails until the interrupted upgrade is settled.

### Length

`durationMs` is what the file itself states. It is never estimated from the size or
the bit rate. It can differ from what the decoder produces by about one codec frame,
and a damaged file can state a wrong length.

| Extension | Length comes from | Null if |
| --- | --- | --- |
| `flac` | Sample count in STREAMINFO | The encoder left it out |
| `wav` | Size of the audio data | The file is cut off, or was written without a size |
| `m4a`, `m4b` | Length of the first audio track after edits | The file is fragmented, or its index is damaged |
| `mp3` | Frame count in a Xing or Info header, less the padding the encoder noted | There is no such header, or its size does not match the file |
| `aac` | Nothing: raw ADTS states no length | Always |

Most encoders write the MP3 header, for variable bit rates too. Without it, only
reading the whole file would tell, so the length stays unknown.

The player reads the length from the file it already opened, on a thread of its own,
once the decoder has started. It makes at most 512 small reads, begins none after 5
seconds, and decodes nothing. A read that hangs cannot be cancelled. While four of
them hang, the length of further files stays unknown, until one of the four answers.
Playback waits for none of this.

## Folders

`play` with a folder plays its playable files in order and then stops. It does not
enter folders inside it. Numbers in names sort by value, so `2` comes before `10`,
and letters sort without regard to case. `list` keeps its plain byte order. Tags and
disc numbers are not read. `play .` plays the files in the library root itself. A
queue has the same limits as `list`: 16,384 entries examined and 1,024 files. `play`
prints `list_truncated` and `unsupported_names` on standard error when they apply. A
folder without playable files is refused with `nothing_playable`.

The names are read once, by `play`. Each file is opened, with every check repeated,
only when its turn comes or shortly before, so files may change until then.

- `next` starts the next file. On the last file, or a single file, it ends playback.
- `previous` starts the file before if the current rendered position is at or
  before 3 seconds. Later it restarts the current file. A restored position or
  a seek counts even while paused. On the first file, or a single file, it
  always restarts.
- Both discard audio already queued for the device, by starting the output again.
  Both keep a paused player paused, at the start of the chosen file.
- `pause`, `resume` and `seek` act on the current file. A seek also discards audio already
  queued for the device. Past the end of the file, it moves on to the next one. `stop` clears
  the queue.
- With nothing playing, `next` and `previous` are refused with `not_active`.
- `repeat all` begins the folder again after its last file, and `next` goes from the last file to
  the first. `repeat one` plays the same file again and again; `next` still moves on. A single file
  repeats with both, and can have a short gap before it begins again; `next` ends it. A round with
  less than a second of sound lasts a second. If no file in the folder can be played, it ends as `failed`.
- `shuffle on` plays every file of the folder once, in any order. What plays goes on, and
  `previous` goes back through the files that came before in this order. `shuffle off` goes on from
  the present file in the order of the folder. With `repeat all`, the same order comes again.
- Both can be set at any time, and stay until the player ends. A whole book or episode from a music
  server is never shuffled, and does not begin again; one of its files, played alone, repeats.

A file that cannot be opened or decoded is skipped and noted in `status`. If it fails
part of the way through, the part before is heard. A file that is tried again and
plays is no longer counted. After `previous`, bad files are passed towards the start;
if none plays, the search turns round. If no file in the folder can be played, the
state becomes `failed` with the error of the file tried last.

Some trouble ends the queue as `failed` instead of skipping through it:

- A lost output or a missing program.
- A decoder stall, as defined under [Failures](#failures), in a file that has
  produced audio since `play`, `next`, `previous` or the queue started it. A seek
  does not start it again. `status` keeps the file and position, so it can be played
  again. So one damaged file that hangs `ffmpeg` after some audio ends the whole
  album.
- A second decoder stall with no audio since the first. The first is skipped like any
  bad file, because one damaged file can stall `ffmpeg`. Two in a row suggest storage
  that hangs. Files skipped for other reasons, `next` and `previous` do not count as
  audio.
- Storage that takes 15 seconds to open one file, reported as `library_io`. Files that
  are slowly refused each have that time to themselves, so many of them can take long.

An open that hangs cannot be cancelled. The player gives it up and allows four such
opens at once. While all four hang, no folder can start its next file, and the queue
ends after 15 seconds with `library_io`. `play` with a single file still works.

One output program runs from file to file. No decoded frame is dropped or repeated
between files, and the next decoder starts once the current one has finished
decoding, usually a fraction of a second before its audio is needed. If the next
file is not ready in time, silence fills the gap. This is **not** a promise of
gapless playback: MP3 and AAC files can carry encoder padding, and it is heard
wherever `ffmpeg` does not remove it.

## Audiobookshelf

You can copy a book or a podcast episode from an [Audiobookshelf](https://www.audiobookshelf.org/)
server, and then play it like any other folder. The player itself does not connect to the
server. Your progress is never reported to it.

You need an API key of the server, best of a user who may only read, and an `https://`
address. For a server that has only `http://`, see [below](#a-server-without-https). Save
the key in a private file, and add the account once:

```sh
cassist-engine player source add --account "$HOME/books.account" \
  --url https://books.example < KEYFILE
```

Then delete `KEYFILE`. If the server has a certificate of your own, name it with `--ca`, in PEM
format. `--ca` takes the certificate of the authority that signed the server's, or the server's
own if it signed itself. The latter must not be an authority too, as `openssl req -x509` makes
it: add `-addext basicConstraints=critical,CA:FALSE` there. The name of the server is looked up
only now, or you give its address with `--address`. If the address changes, delete the account
file and add the account again.

```sh
cassist-engine player source list --account "$HOME/books.account"            # libraries
cassist-engine player source list --account "$HOME/books.account" LIBRARY    # what is in one
cassist-engine player source episodes --account "$HOME/books.account" PODCAST
cassist-engine player source fetch --account "$HOME/books.account" \
  --into /srv/music/book ITEM
cassist-engine player play book
```

For an episode, `fetch` takes the IDs of the podcast and of the episode. A list has pages of
100: add the number of the page.

- `fetch` copies whole files, up to 32 GiB, and only then can you play them. A copy that
  fails or is stopped leaves nothing. If the command is killed, a folder whose name begins
  with `.cassist-incomplete-` stays, which you can delete.
- It copies FLAC, MP3, M4A, M4B, AAC and WAV, and refuses the whole item if one file has
  another type. It never deletes a copy.
- The account file holds the key and has the mode 0000. The command opens it for a moment,
  and only while no player runs. Stop the player itself for `list`, `episodes` and `fetch`:
  `player stop` is not enough. A player that is started in that very moment waits for up to
  2 seconds, and then ends with `already_running`. The installed service tries again. Run the
  commands with the same `XDG_RUNTIME_DIR` as the player, which is so in every normal login:
  otherwise they cannot see it.
- The mode protects the key only from helper programs with [limits](#limits-of-ffmpeg-and-aplay).
  Without `--state`, with a `--device` that does not begin with `plughw:`, or if `status` says
  `lan_helpers_not_protected`, a helper that a damaged music file took over can read the key.
- Keep the account file on a local disk. If its disk hangs, no player can start until the
  command has ended. If a command was ended with `kill -9`, the file can stay open for you and
  for helpers: run `source list` with `--account` once before you start the player.

### A server without https

Many servers at home have only `http://`. **Then anybody in your network can read the API key and
what you play, and can use the key as you.** If you accept that, say so when you add the account:

```sh
cassist-engine player source add --account "$HOME/books.account" --allow-plain-http \
  --url http://192.168.1.30:13378 < KEYFILE
```

- The address must be in your own network: 10.x, 172.16 to 172.31, 192.168.x, fd, or this
  computer. Others are refused, because the key would go through the internet.
- It is never chosen for you. A server with `https://` that cannot be reached is not tried again
  without encryption.
- Best make a user on the server who may only read, and use that user's key. If you later use
  `https://`, delete this key on the server and make a new one.

### Source service

The account file stays shut while a player runs. So start a service before the player. It
reads the key once and then stays:

```sh
mkdir -p "$HOME/.cache/cassist-source"
cassist-engine player source serve --account "$HOME/books.account" \
  --cache "$HOME/.cache/cassist-source" --limit 20
```

Then start the player with one more option, `--source-cache` and the same folder. If that folder is
missing, or lies in your music folder or around it, the player says `source_cache_unavailable` and plays
music, but no books. It looks again each time that somebody wants a copy, so a folder that
you make later is found. (A player that runs as a service with a hidden home, as the installer sets it up,
may see it only after a restart.) Without
`--account`, the commands now go to the service:

```sh
cassist-engine player source list
cassist-engine player source play ITEM
cassist-engine player source play PODCAST EPISODE
cassist-engine player source play --from-start ITEM
```

To see whether the service runs, reaches the server and is accepted there:

```sh
cassist-engine player source check
```

It names no title. For programs, `check` and `add` have these exit codes. The sentences can change
from version to version, and the codes stay:

| Code | Meaning |
| --- | --- |
| 0 | `check`: the server answers and accepts the key. `add`: the account is saved |
| 10 | The server refused the API key |
| 11 | The server could not be reached, was not ready, or did not answer in time |
| 12 | No source service is running for this user |
| 13 | `add`: there is something with the name of the account file already, whatever it is. The server was not asked |
| 1 | Anything else, also a service that does not answer `check` within 10 seconds |

**Give `--cache` a new folder of its own.** The service removes old copies there by itself. So it refuses a folder
with anything else in it, such as music; only hidden files and `lost+found` may be there. It removes only files that it has made: if
you put something into a copy, or a disk is mounted in it, all of that copy stays, and the service writes
`source_copy_left` with its name. Keep nothing of your own there all the same.

If an older version used such a folder until now, the service does not start after the update and says what to do.
Nothing in the folder is changed, and the player goes on playing your own music, but no books. To have them again:

1. Stop the player.
2. Make a new folder: `mkdir -p "$HOME/.cache/cassist-source"`
3. Start the service with `--cache "$HOME/.cache/cassist-source"`, and then the player with `--source-cache` and the
   same folder.

Books are copied again when you play them. The old copies are the folders with 32 letters and digits as their name; once
the books play, you can delete these by hand.

**A user of its own,** for a package that wants to keep the key of the server away from the player. Give `serve` two more
options, `--socket PATH` and `--engine-user NAME`, the user of the player. The folder of the socket must belong to the
user of the service, and nobody else may write there. Both users need its group, and the group must be able to read the
copies. The player and all commands then need two variables, both or none: `CASSIST_SOURCE_SOCKET` with the same path,
and `CASSIST_SOURCE_USER` with the user of the service. If they make no sense, the player starts all the same and plays
your music, but no books, not even those that are copied already: it cannot know whose files they are. Nothing is
deleted. It writes `source_user_refused` once, and `status` shows it as `source`. Correct them
and start the player again, and the copies play as before. Home Assistant and other paired devices only show that the books cannot be reached, without this reason. Each side asks the system who is at the other end and talks to nobody else, not even to root.

**Without a user of its own, the service and the player are the same user.** Then a fault in the service could also reach the
key with which devices are paired.

A service of systemd can have `Type=notify`: `serve` says that it is ready once it has read the key. From
then on a player can be started.

A book or an episode begins where the user of the API key stopped on the server, or at the
start if it is finished there. **The player does not tell the server how far you listen.** So
without another app that does, it begins at the same place every time. Playing one of its files
always begins at the start of that file.

Two things can go wrong with that place. A far position in a long MP3 file takes time to reach,
because the file is read from its start. On slow storage that can be too long, and the file
is then skipped: use `--from-start`, or play one file. And if the file with that place and all
files after it are damaged, the files before it are not tried.

After an update, restart both the player and the source service. If only one of them is newer, your
own music plays on, but books may be missing until both are.

`play` copies the whole item first, which can take minutes for a long book, and then the
player starts it. Ending the command ends the copy. Only one copy is made at a time.

The cache holds up to `--limit` GiB, 20 without that option. If it is full, the copy used
longest ago is removed, but never the one that plays. That can also happen for a copy that
then fails. A copy is used again while the server lists the same files in the same order
with the same start times and lengths. After upgrading from a cache without timing information,
the first online play of each item copies it again. Changing only the listening position
does not download the files again. A replacement with the same file details and timing is
not detected. In particular, if a length stays unknown, a change to it can go unnoticed. The
cache must not be in the music folder. Use it for nothing else: the service removes folders in
it whose names look like its own.

Paired devices see the server as the folder `Audiobookshelf` in the root of your music. A book or
an episode is copied when somebody plays it there for the first time. The device then says that
the player is busy: play it again when the copy is done. A device that knows how shows the copy
instead, and the item then starts by itself: not after a pause, and not later than 15 minutes. Books that
are already copied can be played meanwhile. **Everybody who uses a paired device sees the titles
of your books and podcasts there, and the device can keep what was played,** as the history of
Home Assistant does. If the source service does not run, the folder is still there but cannot be
opened.

While a book plays, devices that ask for it get the title of the book together with that of the file,
such as `A Book: Chapter 3`. A copy from an older version shows only what the file says.

What is copied is also in the folder `Already copied` there. It can be played while the server is
away, but begins at the start if the server does not answer in time. Choosing a copy whose
timing differs from the server's, or predates timing checks, also starts it from the beginning.
Copies made before the service recorded titles and file lists are not in that folder.

The service has the key and the network, and never opens the player's state folder. The
player does not have that key and never connects to the server. The installer does not start
the service yet.

This was tried by hand with Audiobookshelf 2.39.0 and synthetic files. The automatic tests use
a synthetic server.

## Formats

The first audio stream in a file is played. Its codec must be listed here for the
file's extension:

| Extension | Accepted codecs |
| --- | --- |
| `flac` | FLAC |
| `mp3` | MP3 |
| `m4a`, `m4b` | AAC, ALAC or MP3, in an MP4 container |
| `aac` | AAC, as a raw ADTS stream |
| `wav` | Little-endian PCM: unsigned 8-bit; signed 16-, 24- or 32-bit; 32- or 64-bit float; A-law; mu-law |

Any other codec fails with `decoder_failed`, even if the installed `ffmpeg`
supports it.

Pause sends silence and keeps the device open; stop releases it. A pause takes effect after
audio already queued for the device. A seek and another `play` discard that audio by starting
the output again, like `next`. So the sound card is closed and opened again; whether a real
card clicks then has not been tried. Once the last audio of a track has been rendered, pause
no longer holds it and the track ends.

A seek past the end counts as a normal end of track: the state becomes `stopped`,
not `failed`. So does a seek in an MP3, more than one second in, to a place after which nothing can be decoded. A seek beyond 7 days is refused with `invalid_position`. Seeking in
raw ADTS files is approximate. Seeking in MP3 reads the file from its start to find
the right audio, without decoding it, so far seeks in very long files start after a
silence on slow storage.

Compared sample by sample with a decoder of the whole file, `ffmpeg` 6.1 and 7.1 give the same
sound after such a seek, or begin at most one sample apart, in synthetic files with tags, false
frame headers, joined parts and changing bit rates. Where the sample rate changes within a file,
the place was right to within a tenth of a millisecond with 7.1. A synthetic MP3 without a stated
bit rate ("free format") from its start on hardly played at all, with or without a seek.
With 5.1, a seek landed at the same places as with 7.1, at 20 places in two synthetic files, of which
one changes its sample rate and one turns to free format in the middle. Behind such a change, a full
decode with 5.1 was silent at some places where the seek gave sound.

Raw `hw:` devices are refused with `unsupported_device`: they do not convert, and
may play at the wrong speed. Use `default` or `plughw:`. Other names that bypass
conversion, such as an alias for a raw device, cannot be detected.

`player_busy` or `timed_out` means the outcome is unknown: check `status` before
trying again.

A command that the player has not finished 4 seconds after taking it gets
`player_busy`, also if it only waited behind others. `list`, and a `play` that still
waits for storage, get `timed_out` after 10 seconds. At most four commands wait
while the player is busy with another, and further ones get `player_busy` at once.
`stop` is never refused because the queue is full, but it keeps its turn behind what
is already waiting.

`library_busy` means four `list` or `play` requests are already waiting for storage,
or that the system has no thread to spare. The other commands still work.

## Failures

- **Decoder stall:** If the decoder produces nothing for 15 seconds while audio is
  needed, the file fails with `decoder_failed`. In a folder, only a first stall
  before any audio skips the file; otherwise the queue ends: see
  [Folders](#folders). The first audio after a seek may take 30 seconds, except that
  a seek to 0 has the ordinary 15 second limit. MP3 is read from the start to
  find the position, so it gets a further twentieth of the position, up to 5 minutes
  in total. Until then the output is silent: before `aplay` gets
  its first sound, the player sends it nothing at all unless it is paused, so that this sound
  does not have to wait behind silence. A pause ends a stall that has not
  failed yet, and after the resume the decoder gets its full time again. So
  alternating `pause` and `resume` can postpone the failure. Repeating `resume`
  alone changes nothing.
- **Damaged files:** A file with no decodable audio, or an MP4 whose index is
  missing, fails. `ffmpeg` skips damaged parts and reports success for most
  truncated FLAC, MP3, AAC, WAV and MP4 files, so these can end early and look
  like a normal end.
- **Killed engine:** If the engine is killed, closed pipes normally end both
  programs. A decoder that hangs without writing, or an `aplay` stuck in the sound
  driver, can survive. A decoder that spins is limited to one hour of CPU time.
- **Unresponsive storage:** If a network or FUSE filesystem stops responding,
  commands can return `player_busy` until it recovers. If it blocks the player's
  own thread, for example while closing a track, sound stops too. If the system had no
  thread to spare when a `play` was refused, its file is closed by the next `list` or
  `play`, whoever sends it. That one can then hang too. Others still work meanwhile:
  only one request at a time closes such files.

## Access

- The server opens the library root once. Every later open uses `openat2` below
  that directory and refuses `..`, absolute paths, symlinks and magic links. Only
  regular files play. The root itself may be reached through a symlink. Other
  filesystems mounted inside the library are readable.
- The control socket is `$XDG_RUNTIME_DIR/cassist/player.sock`. Its directory is
  mode 0700 and the socket is mode 0600. The server and client each check that
  the other has the same UID. There is no network listener unless you turn on network
  control.
- `pair`, `paired` and `unpair` need more than the right user, because `ffmpeg` and
  `aplay` run as the same one. The server makes an empty file with a random name in that
  directory, and the command has to change its mode. If it cannot, the answer is
  `owner_not_confirmed`. If the server cannot make the file, for example because that
  directory is full, it is `confirmation_unavailable`. This keeps out a helper only if it was started with limits that
  forbid such a change.
- A request is one JSON line of at most 4 KiB, answered by one JSON line. Eight
  connections are served at once. Reads, writes and commands have deadlines.
- A lock on the socket directory allows one server per user. The kernel releases
  it if the server dies, so the next server can safely replace a stale socket.
- Messages contain error categories, not library paths. `list` and `status` print
  library-relative paths to the user who asked.

## Decisions

**Output is unsynchronised.** With a sound card, this player does not join a broadcast,
follow a shared clock or align with another endpoint. With `--speakers`, it sends what the
[speaker program](speaker.md) needs for that. `renderedPositionMs` counts
audio the engine produced, not audio heard. Buffering in the output program, ALSA
and the device is not measured, so `presentation` is `unknown`. No timing or
synchronisation accuracy is claimed. Synchronised listening remains the job of
the [broadcast architecture](architecture.md).

**`ffmpeg` and `aplay` are external programs.** The owner supplies both paths. The
engine gains no codec or ALSA dependency, and neither program is bundled or distributed.
Decoder faults stay in a separate process, but that process has the rights of the same
user. Only with `--state` do both get [limits](#limits-of-ffmpeg-and-aplay) against a
hostile file. The cost is
extra processes, and the installed `ffmpeg` must include decoders for the codecs above.

**The folder queue is private to this player.** The [v1 API](../api/v1/README.md)
has no autonomous queue advance. That rule is unchanged: it governs sessions that
controllers share over the network, where a queue that moved by itself would race
with their conditional commands. Here one user on one machine asks one process to
play a folder. The queue is a list of names in memory, has no entry IDs or revisions,
is not stored, and is not visible to any v1 session. It must not become a way around
the v1 contract.

**Watchers are told when the position leaves its line.** Code inside the server can
wait for changes and work out the position in between, so a position that moves in real
time wakes nobody. Each seek, pause and resume is counted. So is a position more than 1
second ahead or behind, once content is rendered again: waits and clock drift add up,
and time that is caught up does not count. A device that does not play in real time,
such as ALSA `null`, runs ahead and causes about one such change a second. The counts
are not part of `status`.

**The CLI is outside the app WSS rule.** The [app transport decision](ws-routing.md)
governs how apps choose between verified local WSS and the remote path. This CLI is
not an app: the same user, on the same host, controls their own process. Kernel
peer credentials identify the caller, and no traffic leaves the host. There is no
endpoint to discover, no credential to issue and no remote route to select or fence.
The socket must not be proxied or forwarded to give an app control. An app must use
the authenticated WSS contract.
