# Private install on one owner machine

**This cannot be used on a real machine yet.** The [release policy](releases.md)
allows deployment only through a GitHub Release. This tool is not a release, so
it needs the owner's exception for one named machine. No exception exists today.

`install`, `upgrade` and `rollback` refuse to run unless
`tools/private-install/owner-exception.json` is committed, is identical on
`origin/main` and in the commit being installed, and names this machine:

| Field | Value |
| --- | --- |
| `schema` | `1` |
| `machine` | The one-way value the refusal prints for this machine, not its machine ID |
| `owner` | Who granted the exception |
| `decision` | Where the decision and its limits are recorded |

Only the owner can grant it, and it needs the usual review. `status` and
`uninstall` work without it. This guards against mistakes. It is not a security
boundary: anyone who can edit the tool or the local Git data can get past it.

The tool builds the committed engine and runs its local player as a service for
one ordinary user. It uploads nothing, opens no network listener, and needs no
account. It never uses `sudo` and never writes to the music folder.

## What the machine needs

- 64-bit Linux on arm64 or x86_64, with systemd and a normal user login.
- Python 3.10 or newer, git, `busctl` (part of systemd), a C compiler, and the exact Rust version pinned in
  [the CI workflow](../.github/workflows/scaffold.yml). The tool does not install them.
- `ffmpeg` and `aplay`, a readable music folder, and a working ALSA device.
- A clean checkout of the commit to install, with no untracked files.

The first build may download the Rust packages named in `Cargo.lock`. After that
the build itself runs offline.

## Commands

Run these from the checkout, as the user who will play music:

```sh
tools/private-install/private_install.py install --library "/path/to/music" --device default
tools/private-install/private_install.py status
tools/private-install/private_install.py upgrade
tools/private-install/private_install.py rollback
tools/private-install/private_install.py uninstall
```

- **install** checks everything first and lists all problems together. Nothing
  changes if anything is wrong. The sound check plays a tenth of a second of
  silence. Run it again with other options to change the settings; use `--ffmpeg`
  or `--aplay` if those programs are not on `PATH`.
- **upgrade** installs the commit now checked out and keeps the settings.
- **rollback** returns to the previous version and its settings. Running it
  again goes forward again.
- **status** changes nothing. It exits 0 only when the player is healthy.
- **uninstall** removes the service and files this tool created, and nothing else.

Exit codes: 0 success, 1 failed or unhealthy, 2 refused, 130 interrupted. A
refusal comes before the requested change, but a run that has already passed its
checks may first repair what an interrupted run left behind.

## If something goes wrong

A new version must stay running and healthy within about 45 seconds. Otherwise
the previous version and settings are put back. A failed first install removes
the service. If a run is interrupted, run the same command again: it first
settles the unfinished work. Check `status` before repeating `rollback`, because
a finished rollback would be reversed. Only one run can work at a time.

Changing version restarts the player, so the music stops. The player's own log is
in `journalctl --user -u cassist-player.service`.

## Playing after a restart without logging in

User services normally start at login and stop at logout. If the account is set
up that way, the tool says so and mentions `loginctl enable-linger`. It does not
change this, because it affects all of that user's services.

## Where things are

| What | Where |
| --- | --- |
| Versions, settings and lock | `~/.local/share/cassist-private-player/` |
| Service | `~/.config/systemd/user/cassist-player.service` |

`XDG_DATA_HOME` and `XDG_CONFIG_HOME` are respected. The service file names the
data folder that owns it. A run with another data folder is refused, as is any
service that this tool did not create, on disk or loaded in systemd. The install
also records its service file, and systemd must look for services in that same
folder. If either does not match, nothing is changed.

The music folder must not overlap any folder where files are removed: the two
above and all of `$XDG_RUNTIME_DIR`, which the system empties at logout. Links
and bind mounts are resolved first. The tool also refuses to work while anything
is mounted inside a folder it manages.

`$XDG_RUNTIME_DIR/cassist` is shared with a player started by hand, so neither
systemd nor this tool ever removes it. The tool refuses to install while such a
player is running. Each version is stored by commit with its SHA-256 digest. At
most three are kept, always including the active and rollback versions. Rust's
shared download cache is not removed by uninstall.

The service sees every folder, including the music, as read-only, apart from its
private runtime folder and `/tmp`, which ALSA needs to share a sound card. It may use the sound card, local sockets and child
processes, but not the network. Names with spaces, `%`, quotes or
backslashes work for the music folder and tools. Names that are not UTF-8 are
refused. So are line breaks and control characters in the music folder's name,
and those, quotes or backslashes in the data folder's name, because systemd
cannot handle them there.

## Tests and limits

```sh
python3 -B -m unittest discover -s tools/private-install -v
```

The tests are offline and use a temporary home with a stub player, build and
systemd. They do not prove a real build, service, sound device, reboot or target
machine. Check those on the named machine once its exception is recorded.
