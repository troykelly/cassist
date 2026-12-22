# Local music player

A private command-line player for one Linux user. It plays files from one local
directory through one ALSA device. It needs no account, app or network.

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
cassist-engine player pause
cassist-engine player resume
cassist-engine player seek 90000            # milliseconds from the start
cassist-engine player stop
cassist-engine player status
```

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
| `error` | Error category, or null |
| `presentation` | Always `unknown` |

`list` prints one sorted entry per line, relative to the library root, with `/`
after directories. It shows directories and `flac`, `mp3`, `m4a`, `aac` and `wav`
files. One request reads one directory, examines at most 16,384 entries and
prints at most 1,024. If either limit applies, it prints `list_truncated` on
standard error. When the first limit applies, the entries shown are an arbitrary
part of the directory. Entries whose names are not UTF-8, or contain control or
text-direction characters, are not shown or playable. Standard error reports
their count as `unsupported_names`.

`aac` means a raw ADTS stream. AAC in an MP4 container must be named `m4a`.

Pause sends silence and keeps the device open; stop releases it. Pause and seek
take effect after audio already queued for the device. Once the last audio of a
track has been rendered, pause no longer holds it and the track ends. Seeking past
the end finishes the track. Seeking in raw ADTS files is approximate. Seeking in
MP3 decodes from the start to land on the right audio, so far seeks in very long
files start after a silence.

Raw `hw:` devices are refused with `unsupported_device`: they do not convert, and
may play at the wrong speed. Use `default` or `plughw:`. Other names that bypass
conversion, such as an alias for a raw device, cannot be detected.

`player_busy` or `timed_out` means the outcome is unknown: check `status` before
trying again.

`library_busy` means four `list` or `play` requests are already waiting for
storage. The other commands still work.

## Failures

- **Decoder stall:** If the decoder produces nothing for 15 seconds while audio is
  needed, playback fails with `decoder_failed`. After a seek the limit is longer,
  because some files must be decoded from the start. Until then the output is
  silent.
- **Damaged files:** A file with no decodable audio, or an MP4 whose index is
  missing, fails. `ffmpeg` skips damaged parts and reports success for most
  truncated FLAC, MP3, AAC, WAV and MP4 files, so these can end early and look
  like a normal end.
- **Killed engine:** If the engine is killed, closed pipes normally end both
  programs. A decoder that hangs without writing, or an `aplay` stuck in the sound
  driver, can survive. A decoder that spins is limited to one hour of CPU time.
- **Unresponsive storage:** If a network or FUSE filesystem stops responding,
  commands can return `player_busy` until it recovers.

## Access

- The server opens the library root once. Every later open uses `openat2` below
  that directory and refuses `..`, absolute paths, symlinks and magic links. Only
  regular files play. The root itself may be reached through a symlink. Other
  filesystems mounted inside the library are readable.
- The control socket is `$XDG_RUNTIME_DIR/cassist/player.sock`. Its directory is
  mode 0700 and the socket is mode 0600. The server and client each check that
  the other has the same UID. There is no network listener.
- A request is one JSON line of at most 4 KiB, answered by one JSON line. Eight
  connections are served at once. Reads, writes and commands have deadlines.
- A lock on the socket directory allows one server per user. The kernel releases
  it if the server dies, so the next server can safely replace a stale socket.
- Messages contain error categories, not library paths. `list` and `status` print
  library-relative paths to the user who asked.

## Decisions

**Output is local and unsynchronised.** This player does not join a broadcast,
follow a shared clock or align with another endpoint. `renderedPositionMs` counts
audio the engine produced, not audio heard. Buffering in the output program, ALSA
and the device is not measured, so `presentation` is `unknown`. No timing or
synchronisation accuracy is claimed. Synchronised listening remains the job of
the [broadcast architecture](architecture.md).

**`ffmpeg` and `aplay` are external programs.** The owner supplies both paths.
The engine gains no codec or ALSA dependency, and neither program is bundled or
distributed. Decoder faults stay in a separate process. The cost is extra
processes, and supported files depend on the installed `ffmpeg`.

**The CLI is outside the app WSS rule.** The [app transport decision](ws-routing.md)
governs how apps choose between verified local WSS and the remote path. This CLI is
not an app: the same user, on the same host, controls their own process. Kernel
peer credentials identify the caller, and no traffic leaves the host. There is no
endpoint to discover, no credential to issue and no remote route to select or fence.
The socket must not be proxied or forwarded to give an app control. An app must use
the authenticated WSS contract.
