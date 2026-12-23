# Title, artist and album · v1 binding

An addition to the [local player extension](local-player.md). A paired client sees what the file that
plays says about itself. Without this addition, everything stays as the local player extension says.

**Privacy:** the names in a file can be personal, like the name of the file. Whoever grants a device access
must be told of them first, [as of everything else that it sees](local-player.md). Clients and engines must
not put them in logs, diagnostics or telemetry.

## Negotiation

The client offers exactly one `Cassist-Player-Tags: 1` header beside `Cassist-Local-Player: 1`. An
engine that supports it, and echoes the other header, echoes exactly one. The rules for a missing,
duplicate or malformed offer or echo are [the same](local-player.md#negotiation). It is independent of
other additions. Only on a connection with both echoes does what follows apply.

## Snapshots

Every snapshot, in a watch result and in an event, has one more field, `tags`. It is null, or an object
with [exactly these fields](player-tags.schema.json):

| Field | Meaning |
| --- | --- |
| `title` | The title in the file, or null |
| `artist` | The artist, or null. If the file names several one by one, it is the first |
| `album` | The album, or null |

- `tags` is null without a track, if the file says none of the three, and until they are read. That is a
  moment after the track starts. Their arrival, and any other change, is an event.
- They belong to the track in the same snapshot. They are never kept for the next one.
- `track.title` stays what it is, the name of the file. A client shows `tags.title` instead if it is not
  null.
- Each is untrusted text to display, not markup: at most 255 bytes, longer ones are cut, and without
  control or text-direction characters. Unlike a file name, it may hold a slash.
- They are read from FLAC, MP3, M4A and WAV files, and from raw AAC files that begin with an ID3 tag. In
  MP3 and raw AAC, only an ID3 tag of version 2 at the beginning counts, not an older one or an APE tag at
  the end.
- **While a copy from a music server plays**, such as an Audiobookshelf book, what the server says comes
  first, because many clients show nothing but the title:
  - Of a book, `album` is the title of the book. `title` is `BOOK: PART`, where the part is the title in the
    file, or else the name of the file, also if the file has nothing but the title of the book. It is only
    the book if the book has one file, and only the part if that begins with the title of the book. If both
    together are too long, the book is shortened there or left out, but not in `album`.
  - Of a podcast episode, `title` is the title of the episode.
  - Everything else is from the file. An item without a title on the server or called `Untitled`, and a copy from an older
    version, have only what the file says.
  - A client must not take `title` apart at the colon: titles can hold one themselves. It may leave out
    `album` where `title` begins with it.
- Lists of a folder do not have them. There is no artwork.
