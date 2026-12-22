# The local player in Home Assistant

The Cassist integration shows one [local music player](local-player.md) as a
media player: title, position, buttons and Browse media. It talks to the player
directly on your network. It needs no account and no cloud.

**Not released yet.** The integration needs Home Assistant 2026.10.4 or newer and
a player that can be paired. This page describes what it does once both exist.
Install it only from a published release, or earlier if the owner of this project has
explicitly allowed it for your Home Assistant.

## What you see

| Entity | Shows |
| --- | --- |
| Media player | What is playing, the buttons, and your folders under Browse media |
| Status | In words, what is wrong and what to do about it |
| Approval ends | When the pairing ends. Pair again before that day to keep control |

A pairing that is view only shows the same, but has no buttons and no Browse media.
Titles are file names. Everyone who uses this Home Assistant can see them, and
Home Assistant keeps the title of the current track in its history.

## When the player does not confirm a command

A command can get lost on the way, or its answer can. Home Assistant then does not
know whether it worked. It never sends the command again by itself, because that
could skip two tracks instead of one. Check what is playing before you try again.

For about a minute after the player answers again, automations are refused, also
those that stop the music. People can use the buttons.

- **Programs with your access token count as you.** If you gave another program a
  long-lived access token, Home Assistant cannot tell its commands from yours. So it
  can control the player during that minute too.
- **A script that you start counts as you for its first 5 seconds.** After that it
  counts as an automation.

## Stop does nothing while there is no connection

While the media player is "unavailable", Home Assistant drops every command to it,
also Stop, and shows no error. The music can go on. To stop it, run this on the music
computer:

```sh
cassist-engine player stop
```

## Automations cannot start chosen music

An automation can pause, resume, stop or change the track. It cannot start a file or
folder, because the player forgets its list of files when it restarts. Choose music
yourself in Browse media.

When you do, Home Assistant may keep the choice in its own records, for example in the
trace of a script. What it keeps is a random code, not a file name. It no longer works
after the player restarts, and it gives nobody access.

## Old pairings stay on the player

If you pair again, or remove the integration, Home Assistant deletes its own key. The
player still lists the old pairing until it ends, which can take 30 days. To remove it
at once, run this on the music computer:

```sh
cassist-engine player paired      # the list, newest first, with an ID for each
cassist-engine player unpair 3    # removes the pairing with ID 3
```

## Diagnostics

The diagnostics file holds the state of the connection and the player, counts and
delays. It holds no titles, addresses, codes or keys.
