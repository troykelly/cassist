# Private installer

> **A development tool, not the product.** Cassist is for [playing in sync across Google Cast,
> multicast and other network devices](README.md#binding-scope). This page is for people who
> work on it.

It runs the local player as a service for one ordinary user of one computer. It uploads
nothing and needs no account. It opens a port in your home network only if you turn on
[network control](#network-control). It never uses `sudo` and never writes to the music
folder. Nothing updates by itself. Nobody has tried it with a real
sound card yet: [Tests and limits](#tests-and-limits) says what was tested.

There are two ways:

- **[From a release](#from-a-release):** download the finished player. No Rust, Git or
  compiler is needed.
- **From a checkout:** the tool builds the player from the source first. That is a
  developer preview, and the only way until the first version is on the
  [releases page](https://github.com/troykelly/cassist/releases). [First install](first-install.md)
  leads through it, step by step, on Debian 13 or Raspberry Pi OS 13.

## From a release

1. From the [releases](https://github.com/troykelly/cassist/releases), download the
   archive for your computer and `SHA256SUMS` into one folder. `uname -m` says which one:
   `aarch64` needs `arm64`, `x86_64` needs `amd64`.
2. In that folder, check that the download is undamaged. It must say `OK`:

   ```sh
   sha256sum --check --ignore-missing SHA256SUMS
   ```

   This does **not** find a forged download. To check that this project built and approved
   it, you need [GitHub CLI](https://cli.github.com), signed in to any GitHub account. Do
   this before you unpack or run anything from it. Here and below, put in the version and
   the kind of computer that you downloaded, and keep every option:

   ```sh
   gh attestation verify cassist-engine-VERSION-linux-arm64.tar --repo troykelly/cassist \
     --cert-identity https://github.com/troykelly/cassist/.github/workflows/release-publish.yml@refs/heads/main \
     --source-ref refs/heads/main --deny-self-hosted-runners
   ```

   If it reports an error, first check that GitHub CLI is signed in: `gh auth status`. If
   the error stays, do not unpack the archive, and run nothing from it.
3. Unpack it, and check that it fits this computer:

   ```sh
   tar -xf cassist-engine-VERSION-linux-arm64.tar
   cd cassist-engine-VERSION-linux-arm64
   ./install check
   ```

   The last command tests that all files are there, that the player and the installer are
   undamaged, and that the player starts on this computer. It installs nothing.
4. Install, with your music folder and sound card from `aplay -l`:

   ```sh
   ./install install --library "/path/to/music" --device plughw:CARD=Device
   ```

**Keep the folder.** You need `./install` in it for `status`, `rollback` and `uninstall`.
For a newer version, unpack it into its own folder and run `./install upgrade` there.
Then you can delete the older folder: always use the newest one.

Everywhere below, `tools/private-install/private_install.py` is the same tool in a
checkout. In a release folder, write `./install` instead.

## What the machine needs

- 64-bit Linux on arm64 or x86_64, with systemd 252 or newer and a normal user
  login. Debian 11 and Ubuntu 22.04 have older ones and are refused.
- The D-Bus of a user session. On Debian, Raspberry Pi OS and Ubuntu it comes with
  the package `dbus-user-session`, which a minimal system may lack.
- Python 3.11 or newer and `busctl` (part of systemd).
- For a release: the C library of Debian 12, Ubuntu 24.04 or newer. Older ones are refused.
- For a checkout: git, a C compiler, and the exact Rust version pinned in
  [the CI workflow](../.github/workflows/scaffold.yml). The tool does not install them.
  The checkout must be clean, with no uncommitted or untracked files. Any commit will do.
- `ffmpeg` and `aplay`, a readable music folder, and a sound card that ALSA can use.
  Use a `plughw:` device: see [Sound](#sound). The player refuses raw `hw:` devices.
- Permission for this account to create user namespaces, which systemd needs to
  protect a user service. Ubuntu 24.04 and 26.04 do not allow it by default: see
  [Where the install is not possible](#where-the-install-is-not-possible).

### Where the install is not possible

On Ubuntu 24.04 and 26.04, AppArmor stops ordinary accounts from using the user
namespaces that the service's protection needs. The install is not possible there
as the system comes. The tool tests this before it changes anything and refuses.
It never weakens the service, changes system settings or uses `sudo`.

The owner can choose:

- **Another machine**, for example with Debian or Raspberry Pi OS. This is the
  safe choice.
- **Let an administrator allow it.** Setting
  `kernel.apparmor_restrict_unprivileged_userns` to `0` does, but it removes that
  protection from every program on the machine. An AppArmor profile for systemd
  alone would be narrower. Neither has been tested with this tool.
- **Not to install it there.**

From a checkout, each new version downloads the Rust packages named in `Cargo.lock` into a
temporary folder, then builds offline. Your own Cargo configuration is not used,
and the build stops if `/.cargo` has any. The exported source must match the
commit file by file, so local Git attributes cannot change what is built.

## Commands

Run these from the checkout or release folder, as the user who will play music:

```sh
tools/private-install/private_install.py install --library "/path/to/music" --device plughw:CARD=Device
tools/private-install/private_install.py status
tools/private-install/private_install.py upgrade
tools/private-install/private_install.py rollback
tools/private-install/private_install.py uninstall
```

- **install** checks everything first and lists all problems together. Nothing
  changes if anything is wrong. The sound check plays a tenth of a second of
  silence outside the service. If another program is using the device, the tool
  says so and does not test it. Run it again with other options to change the settings; use `--ffmpeg`
  or `--aplay` if those programs are not on `PATH`.
- **upgrade** installs the version of this tool, a release or the commit now checked out,
  and keeps the settings.
- **rollback** returns to the previous version and its settings. Running it
  again goes forward again. It does not need the sound device. It changes the
  installed player, not your checkout.
- **status** changes nothing. It exits 0 only when the player is healthy. It
  explains any interrupted change and which command settles it. It also reports
  an edited service file and any other file that changes the service. Such a file
  makes `status` fail only if it clearly removes protection. Settings that the
  tool does not know are reported as not confirmed.
- **uninstall** removes the service, command and files this tool created, and
  nothing else.

Exit codes: 0 success, 1 failed or unhealthy, 2 refused, 130 interrupted. A
refusal comes before the requested change, but a run that has already passed its
checks may first repair what an interrupted run left behind.

## Controlling the player

`install` adds the command `~/.local/bin/cassist-engine`, a link to the installed
program, so the commands in [the player guide](local-player.md) work as written:

```sh
cassist-engine player status
```

The link always leads to the current version, also after `upgrade` and `rollback`.
Both put it back if it is missing. If something else has that name, the tool
leaves it alone, finishes the install and prints the full path to use. It does
the same if it cannot add the link. A link with the full path of this install's
`current` program counts as the tool's own, even if you made it, so `uninstall`
removes it. The install records where its link is, so `uninstall` finds it even
if `HOME` has changed. If that place cannot be read, `uninstall` still finishes
and says how to check it by hand. It stops only if its own link is there and
cannot be removed, and says what to do.

If `~/.local/bin` is not on your `PATH`, or another program with that name comes
first, the tool says so and prints the full path. It never edits shell profiles.
`status` repeats this advice.

## Network control

**Off unless you turn it on.** Then you can control the player from Home Assistant in your
home network: see [its guide](home-assistant.md).

```sh
tools/private-install/private_install.py lan on --address 192.168.1.20
tools/private-install/private_install.py lan off
```

`lan on` opens one port at one private address of this machine: the one that you give
with `--port`, or else the one used last, or 8443. It needs all of these, or it refuses:

- a sound card used directly. With a sound server, a hostile music file could get
  outside the protection and reach the key;
- an installed service whose full protection is confirmed, before and after;
- a port that is free, and an address that this machine has and other devices can
  use. So 127.0.0.1 is refused, and so are addresses that change by themselves
  (169.254.x.x, fe80::). Keep the address the same, for example with a reservation in
  your router.

Your home folder is then hidden from the player, except for its own folders and the
music. What is left of it is empty and read-only. For that,

- the home folder must be below `/home`, and `HOME` must not be a link;
- the music folder must not be your whole home folder, and must not have a quote or a
  backslash in its name;
- `ffmpeg` and `aplay` must be outside the home folders, as those of the system are;
- a sound device that only your `~/.asoundrc` defines does not work. Use a `plughw:`
  device.

Before `lan on`, and before a new version while it is on, the tool asks the player whether
it can limit `ffmpeg` and `aplay` on this computer. Then it starts programs with each of
the two limits and tries what a hostile music file would. If the limits do not work or cannot be tried, nothing changes. Later starts do not depend on
this: the player itself then keeps network control off, and the music goes on. Once the
player runs, the tool also looks whether its memory and the folder with its key are
closed to other programs in the service. Programs that you run outside the service are
not kept out: they act as you, and can read both.

If the player does not confirm that network control runs, the earlier settings are
put back. The tool does not change a firewall. `lan off` stops the player to close the
port, then starts it again without it, so the music stops. It then really tries to
connect, every time you run it, and says "closed" only if that is refused. Otherwise it
names what still answers, if the system says so, or says that it could not test it. The
player goes on with `--lan-listener none`: it opens no port, but still keeps `ffmpeg` and
`aplay` away from the key. If it cannot, `lan off` and `status` say "Treat the key as
exposed". An older version may not do this: after going back to one and forward again, run
`lan on` and `lan off` once. If `lan off`
is interrupted, the next `install`, `upgrade` or `rollback` finishes it. `rollback` never opens a port
that is closed, and turns network control off if the earlier version cannot have it.
A later `upgrade` does not turn it on again: run `lan on`.

Every command that changes the install also closes the port if network control is not
allowed, because this version does not offer it, or because turning it off was
interrupted. It says so before and afterwards, with the reason. `status` only reports it.

While the player cannot start, for example without a sound card, the port is closed. It
opens for a moment at each retry, every 15 seconds, and stays open once the player runs.
If the check before the start hangs, for example on a dead network drive, the port is
open for about 15 seconds at each retry. Nobody answers there then.

`status` tries the port from this machine and says whether it is open. It names an
address that this machine no longer has, a port that systemd could not keep open, and
the player's own reason if network control does not run. Each of these makes `status`
fail, although the music goes on. It cannot see a firewall or other devices.

If the address changed, run `lan on --address NEW`. The pairings stay valid. Enter the
new address on each device; in Home Assistant, choose Reconfigure, which needs a new
code.

Music does not depend on any of this. The player also starts without the folder below
or without the port. The programs of the check before each start never get the open
port. Other systemd files for the port that start programs or open another port are
outside the player's protection: `status` reports them, and `lan on`, `install`,
`upgrade` and `rollback` refuse.

**The key and the paired devices** are in `~/.local/state/cassist-player`, or below
`XDG_STATE_HOME`. `lan off` and `uninstall` keep them and `uninstall` names the
folder. `uninstall --delete-pairings` deletes them: every device must then be paired
again. It deletes only the player's own files, names what stays, and refuses if something
is mounted in the folder. If you renamed the folder to get a new key, the old one still holds the old key, and
no command deletes it. If the tool cannot remove the install and prints steps to do by hand, that
folder is yours to keep or delete after the player has stopped.

**If the paired devices are from an earlier version** that this one cannot read, the update stays
and the music plays, but network control does not run. `upgrade` and `status` say so. Then run:

```sh
tools/private-install/private_install.py begin-anew
```

It stops the player for a moment, puts the old list aside in the same folder as
`pairings-old-` with the date and a number, and starts the player again. Then pair every device
again. Nothing is deleted, and the key stays. If anything fails, the old list gets its name back.
Never put it back yourself later: a device that you removed could come back.
`uninstall --delete-pairings` deletes these old lists too. With any other list, `begin-anew`
refuses. If you go back to the earlier version after you have paired devices again, that version
cannot read the new list, and network control stays off there. Nothing is lost by that.

**Before a backup of that folder, stop the player:**
`systemctl --user stop cassist-player.socket cassist-player.service`. While it runs,
and after a crash, the folder is closed even to you (mode 0400), so a backup would
miss it. Whoever has a copy of the key can pretend to be this player. If you ever put such a copy
back, look at the list of devices at once and remove what you do not know: a device that you
removed since then can be back with all its rights.

## If something goes wrong

A new version has about 75 seconds to prove itself: one process must answer as
healthy for 10 seconds without restarting. A busy answer counts neither way and
is asked again. A player that reports `failed` right after starting is not
healthy, and neither is one that cannot list the music folder. An empty folder is fine.
If the folder does not answer in time, the tool says so and changes nothing back. If the version does not pass, the previous version and settings are put
back, and the new build is removed. A failed first install removes the service.

Before `install` or `upgrade` changes anything, short-lived services with the same
protection run the check below and try io_uring, which must be blocked. A machine
that fails is refused. So is one where such a service cannot be run or io_uring
cannot be tested, because then nothing is known. The tool also warns if
less than 2 GB of disk space or 1 GB of memory and swap is free. Those limits
are guesses: no build on a small machine has been measured.

Before each start, the service's one command checks its own protection, then becomes
the player. It also runs `ffmpeg` and
`aplay` once to print their versions. It plays nothing. **Sound from the service
is not tested**, including through PipeWire or PulseAudio: play a track to check.
If there is no sound, run `status`. `output_unavailable` or `output_failed` means
that `aplay` could not use the device from the service. If the same device works
with `aplay` in a terminal, the service's protection probably blocks what the
device needs. Run `install` again with a `plughw:` device from `aplay -L`.

If you have just added your account to the group `audio`, restart the computer first.
Logging in again is not always enough: the player gets its rights from a part of the system
that can go on running with the old ones. `install` and `upgrade` refuse then, and `status`
says so.

If a run is interrupted, run `status` first. It says which command continues or
undoes the change. Repeating a finished `rollback` would undo it. The next
`install`, `upgrade` or `rollback` settles the unfinished work before anything
else. After an interrupted install or upgrade, `rollback` only undoes that
change. Only one run can work at a time.

If the player, or a program it started, does not stop, `uninstall` fails and
says so. It reports success only after systemd confirms that the service has
stopped and nothing is left to start it. It finds the service where the install
put it, even if `XDG_CONFIG_HOME` has changed since. If systemd cannot be reached,
it only removes the links that start the service, says whether it found any,
lists what is left and says how to finish.

If the active version is missing or damaged, the tool does not start it. If the
earlier version is intact, `rollback` uses it. Otherwise run `install` from this checkout
or a newer one, which replaces it, or run `uninstall`.

Always manage an install with the newest tool that has changed it, from its checkout or
release folder. An older tool cannot manage it: depending on its age, it says that a newer
version wrote the record, or calls the record damaged. To go back to an older tool, first
run `uninstall` with the newer one: uninstalling with an older one may leave things behind.

If the install record is damaged or missing, run `uninstall`. If the service file
proves that the data folder is its own, it removes the install as usual. If not,
it changes nothing and prints the exact commands to finish by hand. If systemd
does not answer, it suggests deleting nothing, because a player may still be
running: run `uninstall` again later.

Changing version restarts the player, so the music stops. The player's own log is
in `journalctl --user -u cassist-player.service`.

## Playing after a restart without logging in

User services normally start at login and stop at logout. If the account is set
up that way, the tool says so and mentions `loginctl enable-linger`. It does not
change this, because it affects all of that user's services.

If the music folder or its drive is missing at startup, the service tries again
every 15 seconds without giving up, and starts once it appears. The tool records
the drive at install time, so an empty mount point does not count as music. Run
`install` again after moving the music to another drive.

**Before you remove a drive with your music, stop the player:**
`systemctl --user stop cassist-player`. Then remove the drive safely. After you plug it
back in, start the player: `systemctl --user start cassist-player`. While the player runs,
its service can keep the drive in use, even if the computer says that you can remove it.
The player only reads your music, but data that another program has just written there
could be lost. This was seen in a test with stand-ins for drives, not with a real one.

If the drive or the music folder was removed or replaced while the player ran, the player
goes on with the old one. `status` says so and fails, and `install` restarts the player.

If a drive is pulled out without unmounting it, the computer may go on showing its folders.
So `status`, `install`, `upgrade` and `rollback` ask for the drive itself and read a little
of one music file. This can wake up a sleeping disk. If the drive gives no answer within
20 seconds, they say so and fail. Other drives inside the music folder are not checked.

## Where things are

| What | Where |
| --- | --- |
| Versions, settings and lock | `~/.local/share/cassist-private-player/` |
| Service | `~/.config/systemd/user/cassist-player.service` |
| Port for network control, only while it is on | `~/.config/systemd/user/cassist-player.socket` |
| Key and paired devices, only if network control was ever on | `~/.local/state/cassist-player/` |
| Command | `~/.local/bin/cassist-engine`, a link to `current/cassist-engine` in the data folder |

`XDG_DATA_HOME` and `XDG_CONFIG_HOME` are respected. The service file names the
data folder that owns it. A run with another data folder is refused, as is any
service that this tool did not create, on disk or loaded in systemd. The install
also records its service file, and systemd must look for services in that same
folder. If either does not match, nothing is changed, except that `uninstall`
still removes what it can prove is its own.

The music folder must not overlap any folder where files are removed: the two
above and all of `$XDG_RUNTIME_DIR`, which the system empties at logout. Links
and bind mounts are resolved first. The tool also refuses to work while anything
is mounted inside a folder it manages.

`$XDG_RUNTIME_DIR/cassist` is shared with a player started by hand, so neither
systemd nor this tool ever removes it. The tool refuses to install while such a
player is running.

`build` in the data folder is scratch space that exists only during a build. The
tool marks it and deletes everything in a marked one, so keep nothing there. It
never deletes or uses a `build` folder with files but no mark. Each version is stored by
commit, and a release also by its version, with its SHA-256 digest. At
most three are kept, always including the active and rollback versions.

### What the service may do, and what it may not

The player reads music files, which may come from anywhere, so the service that
runs it and `ffmpeg` is kept apart from the rest of your account.

It protects against a damaged or hostile music file that takes over `ffmpeg` or
the player. Such a program can

- read your files, but not change them: everything mounted when the service
  starts is read-only to it, including your home folder and the music. It can
  write only to `$XDG_RUNTIME_DIR/cassist` and to its own empty `/tmp`,
  `/var/tmp` and `/dev/shm`;
- not open network connections. It has a network of its own with nothing in it,
  and io_uring, which gets around the older limit, is blocked;
- not reach other programs through `/run`, `$XDG_RUNTIME_DIR`, `/tmp`, `/dev/shm`,
  shared memory or your terminals. So it cannot ask D-Bus, systemd, Docker, Podman
  or tmux to start programs outside. Of the devices it sees only the sound cards
  and a few harmless ones.

It does **not** protect against

- reading: it can read what you can read. Without network control it has no network
  to send it. With network control on, whoever takes over the player itself could send
  it to a connected device. So the home folders are hidden then, except for the
  player's own folders and the music. Everything outside them stays readable, such as
  `/etc`, other drives in `/mnt` or `/media`, the command lines of your other programs,
  and your home folder itself if it is also mounted at another place;
- sockets that a program keeps in your home folder. If such a program starts
  others on request, that is a way out;
- a sound server, if you allow one: see [Sound](#sound);
- signals: it can stop, slow down or disturb your other programs;
- leaving a program that runs with your rights (a set-user-ID file) where it may write.
  systemd could forbid that, but only together with the way in which the player opens
  music safely, so no music would play. Mostly, such files can only be in folders that
  other accounts of this computer cannot enter. A drive that you may write to and that is
  mounted while the player runs is another place, unless it is mounted with `nosuid`, as
  desktops usually do. With network control on, so is the folder with the key: a program
  that took over the player could open that folder. Another account of this computer
  could then run the file as you;
- recording: a sound card that can record is within its reach;
- a drive mounted later, even inside the music folder: it stays writable to the
  service until the service restarts;
- faults in Linux or systemd.

A crash of the player writes no core file, because its memory could hold secrets.

What this rests on: the service's settings and the check ran in real user sessions with
systemd 252 (Debian 12), 255 and 259 (Ubuntu, after a system setting was changed there),
with a small program in the player's place. On one Debian 13 machine with systemd 257 the
whole installer ran, and the real player played music. A real sound card, a sound server,
Raspberry Pi OS and the real player with network control on were not tested.
Older versions are refused.

An install from before a protection was added gets it at the next `install`,
`upgrade` or `rollback` with the current tool, and `status` says so until then. An
older checkout's tool, used on an install that the current tool has not touched
yet, does not add it, and its `rollback` writes the service file without it. Once
the current tool has changed the install, older tools refuse to.

If a restart fails, an older player may still be running without newer protection.
The tool records that a restart is due before it changes the service, and `status`
fails until a new start has proved healthy. `status` also says when files that
change this service were added or removed after the player started, and `install`
then restarts it. A file that takes protection away keeps the player from starting,
so `install`, `upgrade` and `rollback` name it and refuse before changing anything.

### Sound

Use the sound card directly, with a `plughw:` device from the list that `aplay -L`
prints. That needs no other program. Usually only one program can then use the card
at a time; if another one holds it, playback fails with `output_failed`, and
`install` and `status` name that program if the system says which it is. A card
that is plugged in later is seen without a restart. If the machine had none at all when
the service started, the service waits and tries again. If the system removes the
folder `/dev/snd` with the last card and makes it anew later, the running player
cannot see the card: `status` says so and gives the command to restart the player,
and `install` restarts it.

`default` often leads to PulseAudio or PipeWire. These sound servers let several
programs play at once, but they are a risk here. They take requests to load program
code from every program that may play sound. According to their source, a hostile
music file could use that to run programs as you, outside all protection above. The
whole attack was not tried, and PipeWire's own connection was not shown to be safer
than PulseAudio's. So `install` refuses such a device unless you add
`--allow-sound-server`. The service then sees that one server and no other.

An install from before this was recorded keeps its device, and `status` mentions the
risk. The next `install` or `upgrade` asks for the decision.

With a sound server, the service sees it as it was at the start. If the server starts
or restarts later, the player may have no sound until it restarts too. `status` and
`install` treat that in the same way.

ALSA's own mixing (`dmix`) shares memory between programs, which this service may not
do, so such devices are refused.

Nothing the service needs may be in `/tmp`, `/var/tmp`, `/run` or `/dev`: `install`
refuses a music folder, `ffmpeg`, `aplay` or data folder there. A drive that the
desktop mounted below `/run/media` works, if its name has no colon.

### Names

Names with spaces, `%`, quotes or
backslashes work for the music folder and tools. Names that are not UTF-8 are
refused. So are line breaks and control characters in the music folder's name,
and those, quotes or backslashes in the data folder's name, because systemd
cannot handle them there.

## Tests and limits

```sh
python3 -B -m unittest discover -s tools/private-install -v
```

The tests are offline and use a temporary home with a stub player, build and
systemd, which answers but protects nothing. Where systemd 257, `bwrap` and user
namespaces are available, a few tests also run the service's own settings and
check through systemd's real start program; elsewhere they are skipped as "NOT
COVERED". No test proves a real build, user service, sound device, late drive,
reboot or target machine.

**Drives.** Tried by hand with the real player on a virtual Debian 13 machine, with
virtual removable drives: pulled out while playing, swapped for another one, connected
late, and a drive that hangs. On a drive that mounts on demand, installing and playing
worked, but it was never seen what happens when such a drive is put away after idling. Not
tried: a physical USB stick, a desktop that mounts drives by itself, network folders (NFS,
SMB), and encrypted or RAID drives.

So trust your ears more than `status`. If it finds nothing wrong but you hear nothing, or
the wrong music, check that you can open a song from the drive with another program. Then
restart the player: `systemctl --user restart cassist-player`. If music plays but `status`
reports a problem, follow its advice: the player may still use a drive that is gone.
