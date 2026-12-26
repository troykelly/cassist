# What the app shows about the player

This page is for people who write or test the screens. The full rules are in the
[contract](../api/app-wire/local-player.md). The code is `PlayerRuntime`.

The app is connected only while you can see it. It closes the connection when you leave,
and connects again when you come back. The music goes on.

## States

| State | What the user sees | Why |
| --- | --- | --- |
| `CONNECTING` | The app is connecting | The app was opened, or the user pressed "Try again" |
| `LIVE` | What is playing, folders and buttons | The player reports each change |
| `WAITING` | No connection. The app tries again by itself | The connection is lost and the player worked with this pairing before, or the player asked the app to wait |
| `REMOVED` | The player no longer knows this phone. Pair again | The player refused: the pairing was removed or reset, or not used for 90 days, or its right was taken away. The app shows one text for all, and never decides by a date of its own |
| `NOT_CONFIRMED` | This may not be your player | It could not prove that it is the paired player. The app sent it nothing private |
| `UPDATE_NEEDED` | The app and the player do not understand each other. Update both | The player did not follow the rules when the connection opened, refused to show its state for a reason that the rules do not allow, or sent something that the app cannot read. Nobody can tell which side is older |
| `NO_ANSWER` | The player does not answer or is busy | This pairing has never worked yet, so the app does not try again by itself |

"Try again" works in `WAITING`, `NOT_CONFIRMED`, `UPDATE_NEEDED` and `NO_ANSWER`. In
`WAITING` it skips the wait, but at most once in 2 seconds. It never skips the time that the
player asked for. Then the app tries as soon as that time is over. The later waits stay the same.

## Waiting

The first wait is 2 seconds. Then the app waits 4, 8, 16, 32 and 60 seconds. It adds a random
part of up to half, so that many phones do not come back at the same moment. The player can ask
for a longer wait. The waits start at 2 seconds again after one minute without a problem.

One message that the app cannot read costs only a usual wait, if the player was live. If it comes
before that, or again before the player has been live for a minute, the app shows
`UPDATE_NEEDED`. If the player has worked with this pairing before, the app then tries again by
itself after 15 minutes plus a random part. So it finds a player that was updated meanwhile. In
all other cases of `UPDATE_NEEDED`, only the user can try again. An answer that can be read but
does not fit its request also costs only a usual wait.

Leaving the app and coming back does not shorten a wait after a failure. Without a failure, the
app connects at once.

While the app waits or connects, it can still show the last title and folder. They are old and
can be wrong. The screen must make that clear, and must not move the position.

When the pairing is removed, the connection usually just ends. The app learns the reason at its
next attempt, and only then titles and folders disappear. If the player says that the right is
gone, they disappear at once. They also do if a message of the player breaks the rules.

## Commands

The app sends each command once. It never sends one again by itself, and never keeps one for
later. While a command runs, only Stop can be sent.

Sometimes no reply comes. Then nobody knows whether the command worked. The app says so and asks
the player for its state. Until the answer is here, only Stop works. After that, all buttons
work again. The note "not confirmed" stays until the player accepts a new command, or for one
quiet minute.

The app does not save this on the phone. After a crash or a restart, it always asks for the
state first, and then the buttons work. So it shows the present state. It does not say that an
action before the crash was unconfirmed.

A pairing can be "view only". Then the user can look and browse, but the app sends no command,
not even Stop. This ends when the player says that control is allowed.

## Folders

One folder is open at a time. The app loads more of it only when the user asks. If the user
opens another folder, the old one stops loading.

| Result | What the user should do |
| --- | --- |
| `BROWSE_GONE` | The folder is gone, or the list is old. Start at the top again |
| `BROWSE_EXPIRED` | The list became too old. Open the folder again |
| `BROWSE_BUSY` | The player is busy. Try again in a moment |
| `BROWSE_SLOW` | The disk of the player is slow. Check it, then try again |
| `BROWSE_CLOSED` | There is no connection, or the player cannot read its disk |

## Position

The position is an estimate. It moves only while the player says that it plays, and never goes
past a known length. It does not prove that you can hear the music.
