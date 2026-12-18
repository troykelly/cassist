# Direct stopped queue commands

The Java protocol negotiates the [v1 command binding](../api/app-wire/session-commands.md)
on the existing pinned WSS connection. Move and remove require a current
authorized stopped detail watch snapshot, its v1 revision and stable entry
IDs, and a fresh affirmative edit. Browse results cannot authorize enqueue;
the client has no trusted mapping to a registered session source. Playback,
seek, positional start and HTTP or remote fallback are not offered.

Browse and commands share one request credit. A terminal result confirms only
the command outcome; the detail watch remains the only queue projection. A
lost result after possible send retires the write lease. The integrating owner
must retain the supplied guard across connection and Activity changes. Its
uncertainty flag holds no request, credential or session data. A new authorized initial detail and explicit
acknowledgment are both required before a fresh edit. No command is retried.
An unchanged former validator is not reused after a terminal result: wait for
a changed detail or explicitly refresh the route when appropriate.

`android/check-library-engine engine commands` verifies the native Java
protocol against the actual Rust command producer over pinned TLS. It covers
shared read/watch/command transport, ordering, an ambiguous result, and the
fresh-lease acknowledgment gate. There are no UI controls or device claims in
this slice.
