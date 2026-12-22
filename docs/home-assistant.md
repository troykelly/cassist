# The local player in Home Assistant

The Cassist integration shows one [local music player](local-player.md) as a
media player: title, position, buttons and Browse media. It talks to the player
directly on your network. It needs no account and no cloud.

**Not released yet.** The integration needs Home Assistant 2026.10.4 or newer and
a player that can be paired. This page describes what it does once both exist.
Install it only from a published release, or earlier if the owner of this project has
explicitly allowed it for your Home Assistant.

**Pairing needs a player version that supports network control, with network control
switched on.** If `cassist-engine player pair` gives no code, it says why: follow what it
says. A player that does not know the command is too old.
The [player's guide](local-player.md#pairing-devices) says how to switch network control
on.

## Pair your player

1. On the computer that plays the music, open a terminal as the user who runs the player, and run `cassist-engine player pair`. It shows an address and a code. The code works once, for 5 minutes. Do not share it.
2. In Home Assistant, go to **Settings > Devices & services**, select **Add integration** and choose **Cassist**.
3. Copy the address and the whole code into the form, then select **Pair**. On a phone, it is easier to open Home Assistant in a browser on the computer where you see the code.

If adding Cassist right after removing it shows an unknown error, wait a moment and try again.

If your browser closed or lost its connection while the player was being added, look under **Settings > Devices & services > Cassist**. If the player is there but does not work, open the three dots next to it and select **Reload**. If it is not there, add Cassist again with a new code. If a repair says that a pairing may be left on the player, do what it says.

To let Home Assistant look but not control, run `cassist-engine player pair --view-only` instead.

## Pair again

Approval usually lasts 30 days. Home Assistant reminds you 7 days before it ends. To renew it, or to change between view only and control, run `cassist-engine player pair` again (with `--view-only` for view only). Then go to **Settings > Devices & services > Cassist**, open the three dots next to the player and select **Reconfigure**. If Home Assistant already asks you to pair again, answer that request.

Give the music computer a fixed address, for example with a reservation in your router. If the address changes anyway, see the [player's guide](local-player.md#pairing-devices) first. To go on with the new address, run `cassist-engine player pair` again, select **Reconfigure** as above, and enter the new address and code.

## What you see

| Entity | Shows |
| --- | --- |
| Media player | What is playing, the buttons, and your folders under Browse media |
| Status | In words, how the player is and, if something is wrong, what to do |
| Approval ends | The day the approval ends |

If Status says there is no answer and asks you to reload, check the player first. Then go to **Settings > Devices & services > Cassist**, open the three dots next to the player and select **Reload**.

## Who can see your file names

Titles are file names. Everyone who uses this Home Assistant can see the names of your folders and files, and Home Assistant keeps the title of the current track in its history. View only hides the buttons and Browse media on the screen, but it does not keep names secret: Home Assistant's action `media_player.browse_media` can still read them, also in automations.

## When the player does not confirm a command

A command can get lost on the way, or its answer can. Home Assistant then does not
know whether it worked. It never sends the command again by itself, because that
could skip two tracks instead of one. Check what is playing before you try again.

From then until about a minute after the player answers again, automations are
refused, also those that stop the music. They are not run later. People can use the
buttons. The wait ends sooner when the player accepts a command from a person.

- **Programs with your access token count as you.** If you gave another program a
  long-lived access token, Home Assistant cannot tell its commands from yours. So it
  can control the player during that minute too.
- **A script that you start counts as you for its first 5 seconds.** After that it
  counts as an automation.
- **Apple Home and voice devices count as automations.** This is so for Home Assistant's
  HomeKit Bridge, for Alexa and Google Assistant through Home Assistant Cloud, and for
  Home Assistant's own voice devices and phone calls to it (VoIP), because Home Assistant
  does not say which person it was. During that minute they
  are refused, **also when you ask them to stop the music**. Use the buttons instead.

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

**Do not choose music in the script or automation editor.** The editor saves the
name of the file or folder, together with a random code for it. The name is then in the
script or automation, in its traces, and in backups of Home Assistant. The code stops
working when the player restarts, but the name stays until you delete it there. The
integration cannot prevent this.

## Old pairings stay on the player

Backups of Home Assistant contain the key that controls your player. Keep them private. If you pair again, Home Assistant deletes the old key once the new one has worked for about a minute. If you remove the integration, Home Assistant normally deletes its own copy of the key. Older backups still contain it.

Home Assistant cannot delete the key at once if the file with it was damaged, came from a newer version or could not be read. Then a copy stays in its `.storage` folder. Home Assistant can only clean it up after you have removed all Cassist players. Then it normally deletes the copy soon, but keeps a file from a newer version for at least 30 more days of running. If Home Assistant restarts before that, it goes on when a Cassist player is set up or someone opens the window to add one.

The sure way to make a key useless is to remove its pairing on the player. The player lists an old pairing until it ends, which can take 30 days. To remove it at once, run this on the music computer, as the user who runs the player:

```sh
cassist-engine player paired      # the list, newest first, with an ID for each
cassist-engine player unpair 3    # removes the pairing with ID 3
```

## Diagnostics

What Cassist adds to the diagnostics file is the state of the connection and the player,
counts and delays: no titles, addresses, codes or keys. Home Assistant adds facts about
itself and its open repairs. Those can contain the name that you gave the player.
