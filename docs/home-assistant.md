# The local player in Home Assistant

> **Home Assistant is part of Cassist.** This guide describes today's integration, which controls
> only the local development player. Control of Google Cast, multicast and the [other
> outputs](README.md#binding-scope) is planned.

The Cassist integration shows one [local music player](local-player.md) as a
media player: title, position, buttons and Browse media. It talks to the player
directly on your network. It needs no account and no cloud.

You need Home Assistant 2026.10.4 or newer, and the player of the same version on the
computer that plays the music. [Install Cassist](#install) says how to get both. Until the
first version is on the [releases page](https://github.com/troykelly/cassist/releases),
there is only [a trial of one commit](#a-trial-of-one-commit).

**Pairing needs a player version that supports network control, with network control
switched on.** If `cassist-engine player pair` gives no code, it says why: follow what it
says. A player that does not know the command is too old.
With the installer, `./install lan on --address ADDRESS` in the release folder
[switches it on](private-install.md#network-control).

## Install

### Before you start

- Make a backup of Home Assistant, and keep a copy of it somewhere else.
- Home Assistant must reach the address and port that you give to `lan on`, or to the player
  with `--lan-address`. If the music computer has a firewall, allow that TCP port from your
  home network only. **Never forward the port in your router**, and never open it to the
  internet.
- **Turn network control on with the installer.** Starting the player by hand instead is not
  recommended: a harmful music file could then do more. Play only files from sources that you
  trust, and read [what network control risks](#what-network-control-risks) first.
- Home Assistant needs the internet when you first add Cassist, because it then downloads
  the Python packages that Cassist needs. It needs them again in a new container, and
  after an update of Home Assistant on Operating System.

### From a release

First install the player: see the [installer's guide](private-install.md#from-a-release).

Then switch network control on, in the folder of the release:

```sh
./install lan on --address 192.168.1.20
```

Use the address of the music computer in your home network: `ip -4 address` lists them. The
player must use a sound card directly, with a device that begins with `plughw:`.

Then install the integration, with HACS or by hand.

**Install the same version of both.** Other combinations are not tested. Update the player
first, then the integration. In between, they may not connect. If Home Assistant says that
the versions do not match, update both.

Home Assistant writes the version in another form: it shows release `2026.12.24.1` as
`2026.1224.1`, and preview 1 of it as `2026.1224.1-preview.1`. HACS and GitHub show the
release's own name.

#### With HACS

If HACS is not installed yet, install [by hand](#by-hand).

1. In HACS, open the three-dot menu and select **Custom repositories**.
2. Under **Add custom repository URL**, enter `https://github.com/troykelly/cassist`. Under
   **Type**, choose **Integration**. Then add it.
3. Open Cassist in HACS and select **Download**. **Is there only a preview so far,** with
   `-preview` in its name on the
   [releases page](https://github.com/troykelly/cassist/releases)? Then first open
   **Need a different version?** in the download window, select **Show beta versions**, and
   choose it. Without that, HACS reports an error.
4. Restart Home Assistant.
5. [Pair your player](#pair-your-player).

HACS offers new releases as updates. **Update the player first,** then accept the update, and
restart Home Assistant. Your pairing stays.

HACS does not offer previews by default: choose each one as in step 3. **If you use a
preview, look at the version before you accept an update from HACS:** it can offer an older
release as an update.

#### By hand

1. Download `cassist-home-assistant.zip` and `SHA256SUMS` from the
   [releases](https://github.com/troykelly/cassist/releases) into one folder, and
   [check the download](#check-the-download).
2. In the configuration folder of Home Assistant, the one with `configuration.yaml`,
   delete the folder `custom_components/cassist` if there is one. **Do not unpack over it**:
   files that the new version no longer has would stay.
3. Make a new, empty folder `custom_components/cassist` and unpack the ZIP into it. The
   file `manifest.json` must then be directly in that folder.
4. Restart Home Assistant. An update keeps your pairing. The first time,
   [pair your player](#pair-your-player).

There are no automatic updates if you install by hand.

| Home Assistant | Configuration folder | Restart |
| --- | --- | --- |
| Operating System | `/config`, for example in the app Terminal & SSH | In the settings of Home Assistant |
| Container | The folder on your computer that the container sees as `/config` | Restart the container. A new container downloads the Python packages again |
| Core in a Python environment | Usually `.homeassistant` in the home folder of its user | Restart its service |

The files must be readable for the user that runs Home Assistant.

### Check the download

On Linux, run this in the folder with both files. It shows whether the ZIP was damaged on
the way:

```sh
sha256sum --check --ignore-missing SHA256SUMS
```

It does not notice a forged file. To see whether the file really comes from this project,
you need the [GitHub CLI](https://cli.github.com), signed in to any GitHub account. Keep
every option:

```sh
gh attestation verify cassist-home-assistant.zip --repo troykelly/cassist \
  --cert-identity https://github.com/troykelly/cassist/.github/workflows/release-publish.yml@refs/heads/main \
  --source-ref refs/heads/main --deny-self-hosted-runners
```

If the first command reports an error, download the files again. If the second one does,
check that you are signed in to GitHub. If you are, do not install the file.

### If a new version causes trouble

If a newer version is already out, install that one first: faults are fixed by a new version,
and a published one is never changed.

Otherwise you can go back, unless this was your first version. Do both, so that they have the
same version again: first the player, then the integration.

1. In the folder of the newest release that you installed, run `./install status`. It has two
   lines such as

   ```text
   Active version: 2026.12.24.1, commit ...
   Rollback version: 2026.12.24.1-preview.1, commit ...
   ```

   The player would go back to the second one. `none` means that there is nothing to go back
   to. If both name the same version, you changed a setting since the update, and going back
   would only bring back that setting. Then
   [ask](https://github.com/troykelly/cassist/issues) before you go on.
2. In the same folder, run `./install rollback` once. A second time would undo it. Then run
   `./install status` again: "Active version" is what you have now.
3. Put the same version of the integration back, with HACS or by hand as above, and restart
   Home Assistant. HACS shows a general warning there. Home Assistant writes the version in
   its other form, here `2026.1224.1-preview.1`.

Your pairing normally still works. If Cassist then says that it could not read its pairings,
the older version does not know the newer file. Install the newer version again: Cassist has
kept the file. From the second release on, the release notes say whether going back keeps the
pairing.

**Or restore your backup of Home Assistant,** and take the player back as above. If you have
paired again since then, the backup brings back the older pairing. It works until it ends, or
until you remove it on the player. After that, Home Assistant asks you to pair again.

### A trial of one commit

**This is not a release.** You can try a commit on your own Home Assistant, but **make a
backup first**, and keep a copy of it somewhere else. There are no automatic updates.

The player must come from the same commit. If you use the installer, update it from that
commit first. In a checkout, the installer is `tools/private-install/private_install.py`:
write that where this page says `./install`. If you start the player by hand instead, stop
the service after the update, because an update starts it again.

Run this in the configuration folder of Home Assistant, the one with
`configuration.yaml`. Put the whole number of the commit in the first line:

```sh
COMMIT=PUT-THE-COMMIT-HERE
test -f configuration.yaml &&
echo "$COMMIT" | grep -Eqx '[0-9a-f]{64}' &&
mkdir cassist-new &&
curl -fL -o cassist-new/cassist.tar.gz "https://github.com/troykelly/cassist/archive/$COMMIT.tar.gz" &&
tar -xzf cassist-new/cassist.tar.gz -C cassist-new &&
rm -r "cassist-new/cassist-$COMMIT/custom_components/cassist/tests" &&
echo "$COMMIT" > "cassist-new/cassist-$COMMIT/custom_components/cassist/installed-commit.txt" &&
mkdir -p custom_components &&
{ test ! -e custom_components/cassist || mv custom_components/cassist cassist-new/old; } &&
mv "cassist-new/cassist-$COMMIT/custom_components/cassist" custom_components/ &&
rm -r cassist-new && echo "Installed $COMMIT"
```

It replaces the old files only after the new ones have arrived. If it does not end with
`Installed`, do not restart Home Assistant:

1. Check that you are in the right folder, and that `COMMIT` is the whole number, 64
   digits and letters from a to f.
2. If there is a folder `cassist-new/old` and no `custom_components/cassist`, put the old
   files back: `mv cassist-new/old custom_components/cassist`
3. Delete the folder `cassist-new`, and run all the lines again.

After `Installed`, restart Home Assistant completely. An update keeps your pairing.

To see which commit is installed, run `cat custom_components/cassist/installed-commit.txt`
in the same folder. Home Assistant shows version 0.0.0 for every commit.

**Begin with a view-only pairing**, with `cassist-engine player pair --view-only`. When
the title and status look right, [pair again](#pair-again) with control.

## Pair your player

1. On the computer that plays the music, open a terminal as the user who runs the player, and run `cassist-engine player pair`. It shows an address and a code. The code works once, for 5 minutes. Do not share it.
2. In Home Assistant, go to **Settings > Devices & services**, select **Add integration** and choose **Cassist**.
3. Copy the address and the whole code into the form, then select **Pair**. On a phone, it is easier to open Home Assistant in a browser on the computer where you see the code.
4. Home Assistant then asks for a name and a room. You can select **Skip and finish**: the player is paired.

On the page **Settings > Devices & services > Cassist**, your player's name appears in two lines, each with three dots at its end. This guide always means **the upper three dots**. The lower line says "entities", and its menu has no **Reload**, **Reconfigure** or **Delete**.

If adding Cassist right after removing it shows an unknown error, wait a moment and try again.

If your browser closed or lost its connection while the player was being added, look under **Settings > Devices & services > Cassist**. If the player is there but does not work, open the upper three dots beside its name and select **Reload**. If it is not there, add Cassist again with a new code. If a repair says that a pairing may be left on the player, do what it says.

To let Home Assistant look but not control, run `cassist-engine player pair --view-only` instead.

### Pair from a discovery notice

If the player is set to [announce itself](broadcast-mvp.md#discovery) and Home
Assistant receives the announcement through Zeroconf, you may see an **Unverified**
card under **Discovered**. The notice can be false. Open it to pair a new player,
but get the address and code directly from the music computer as above. Home
Assistant does not use or show the address in the notice. If the player and the
notice do not match, the form sends nothing; you can still use **Add integration > Cassist**.

If Home Assistant dismisses an unopened notice when the announcement goes away,
this does not remove anything already paired. Once Home Assistant marks the flow
as in use, it can still continue with the independent address and code. A notice
never changes the address of an existing pairing; use **Reconfigure** if a paired
player moves. A successful manual pairing closes the matching discovery notice.
The initial tests use synthetic notices. They do not establish live multicast
discovery, or discovery after restarts or address changes (**DISC-HA**).

## Pair again

A pairing stays valid while it is used. It ends about 90 days after the last use, or when you remove it. To change between view only and control, run `cassist-engine player pair` again (with `--view-only` for view only). Then go to **Settings > Devices & services > Cassist**, open the upper three dots beside the player's name and select **Reconfigure**. If Home Assistant already asks you to pair again, answer that request. On **Settings > Devices & services** it appears under **Discovered**, with the player's name and a **Reconfigure** button. Select that button. If you had opened a window to pair again and left it, the request can take about 5 minutes longer.

Give the music computer a fixed address, for example with a reservation in your router. If the address changes anyway, see the [player's guide](local-player.md#pairing-devices) first. To go on with the new address, run `cassist-engine player pair` again, select **Reconfigure** as above, and enter the new address and code.

## What you see

To open the player, go to **Settings > Devices & services > Cassist**, select **1 device**, and then select the player under **Controls**. You can also add it to a dashboard. After Stop there is no Play button: select Browse media, the icon with a triangle, and choose music.

The volume slider sets the volume of the player, not of the sound card. 100% leaves the music as it is. If there is no slider, the player is unavailable or too old, or the pairing is view only. There is no button to mute.

The player keeps its volume over updates and restarts, also of the music computer. A player whose volume nobody has set starts at 50%. If the player does not know the volume you had set, it starts quietly, at 35%. **In rare cases the volume is an older value, and the next music can be louder than you expect:** after you go back to an older version of the player, which can also start at 100%, after you give the player a new key or restore a backup of its key, or when network control was off while the computer restarted. Set the volume before you play music then. The slider alone does not protect your ears or speakers: turn down the amplifier too.

The buttons for **repeat** and **shuffle** are in the player's own window while something plays or is paused. Repeat goes from off to the whole folder, then to one track. Shuffle plays each file of the folder once, in any order. Shuffle and Repeat do nothing to a whole book or episode from a music server: it plays once, in order. The player keeps what you set and uses it for the folders and files you play afterwards, also after Stop, until you turn it off or the player restarts. Automations can set both. An older player does not have these buttons.

With a view-only pairing there are no buttons and no slider. The position bar is still shown, but you cannot move it.

| Entity | Shows |
| --- | --- |
| Media player | What is playing, the buttons, and your folders under Browse media |
| Status | In words, how the player is and, if something is wrong, what to do |
| Cancel copy | A button that cancels the copy of a book or an episode from a music server |

If you remove the pairing on the player, Status can first say that there is no connection. It says "No access. Pair again" as soon as the player has refused Home Assistant once. That usually takes a few seconds, and up to about a minute and a half if the connection was lost several times just before.

If Status says that the versions do not match, update both sides: the player on the music computer and Cassist in Home Assistant. Then restart Home Assistant. In some cases Home Assistant also finds an updated player by itself, within about 25 minutes.

If Status says there is no answer and asks you to reload, check the player first. Then go to **Settings > Devices & services > Cassist**, open the upper three dots beside the player's name and select **Reload**.

If Status says "No access. This Cassist does not know our limits", Cassist on the computer that plays is older than the limit that this device was given. Update it. Home Assistant then connects by itself.

If Status says "This device has no access now", Cassist gives no reason that Home Assistant knows. Ask the person who installed Cassist.

In both cases your pairing is kept, so do not pair again now. A pairing ends after about 90 days without use, and the time without access counts too. If Home Assistant has never been connected with this pairing, select **Reload** as described above once access is back.

## Who can see your names and titles

Everyone who uses this Home Assistant can see the names of your folders and files. For what plays, it shows the title, artist and album that the file itself names, or else the name of the file, and keeps them in its history. An older player shows only file names. View only hides the buttons and Browse media on the screen, but it does not keep names secret: Home Assistant's action `media_player.browse_media` can still read them, also in automations.

If you connect the player to an [Audiobookshelf server](local-player.md#audiobookshelf), the same is true for the titles of your books and podcasts. Everyone who uses this Home Assistant can see them, and the one that plays stays in its history. So does one that you chose and that was copied while nothing else played, even if it never played.

A book or an episode from the server is copied when somebody plays it for the first time. For a long book that can take minutes. **It starts by itself when the copy is ready.** What plays now goes on until then. If nothing plays, the player shows "Buffering" and the title meanwhile. Status says how it stands.

- **A pause stops it from starting by itself,** also one from an automation, for example at the doorbell. So does a copy that takes longer than 15 minutes. Status then says "Copy ready" once it is done: choose the book again, or select Play if nothing else is playing or paused.
- **Automations cannot start the book.** If one runs Play for this player, or for a whole area, while a copy is waiting and nothing else is playing or paused, it gets an error and its script stops there. To go on anyway, add `continue_on_error: true` to that step.
- Home Assistant's own voice command for pause works only while something plays. While a book is copied and nothing plays, use Pause in an automation, or select **Cancel copy**.
- **Tapped the wrong book?** Choose something else, or select **Cancel copy** on the player's page. That button is only available while there is a copy to cancel. It leaves other music alone, and you can add it to a dashboard. Stop ends the copy too, and the music with it.
- If the copy fails, Status says why. "No room" means that the disk of the music computer or the player's limit for copies is too small, or that the book is larger than 32 GiB.
- An older player does not do this: Home Assistant then says that the player is busy, and you have to play the book again later.

**Already copied** in the folder Audiobookshelf holds what was copied before. It also works while the server is away, but a book then begins at its start.

Playing a whole book or episode begins where the owner of the server account stopped, or at the start if it is finished. Home Assistant does not change that place. To begin elsewhere, open the book and play one of its files.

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

If the network breaks, Home Assistant can still show the player as playing for up to about
half a minute. The music on the player goes on.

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

There is one exception. If Home Assistant found its list of integrations damaged, it keeps a copy in its `.storage` folder, with a name that begins with `core.config_entries.corrupt`. While that copy is there, Cassist keeps all old keys, also those that you replaced by pairing again, so that your players still work if you restore the list. Cassist does not delete the copy, and you do not have to: to make an old key useless, remove its pairing on the player, as shown below. Home Assistant's own repair, "Storage corruption detected", says what you can do. If the copy is gone afterwards, restart Home Assistant: Cassist deletes the unused keys about a minute after it has connected. If no Cassist player is left, open the window to add one instead. Removing a player normally still deletes its keys at once.

Home Assistant cannot delete the key at once if the file with it was damaged, came from a newer version or could not be read. Then a copy stays in its `.storage` folder. Home Assistant can only clean it up after you have removed all Cassist players. Then it normally deletes the copy soon, but keeps a file from a newer version for at least 90 more days of running. That file is deleted only while Cassist stays installed. If Home Assistant restarts before that, it goes on when a Cassist player is set up or someone opens the window to add one.

The sure way to make a key useless is to remove its pairing on the player. The player lists an old pairing until it ends, about 90 days after its last use. To remove it at once, run this on the music computer, as the user who runs the player:

```sh
cassist-engine player paired      # the list, newest first, with an ID for each
cassist-engine player unpair 3    # removes the pairing with ID 3
```

## Diagnostics

What Cassist adds to the diagnostics file is the state of the connection and the player,
counts and delays: no titles, addresses, codes or keys. Home Assistant adds facts about
itself and its open repairs. Those can contain the name that you gave the player.

## Remove Cassist

**Remove the player in Home Assistant first, then the files, also with HACS.** Home
Assistant deletes the key only while Cassist is installed.

1. Go to **Settings > Devices & services > Cassist**, open the upper three dots beside
   the player's name and select **Delete**. Do this for every Cassist player.
2. Look under **Settings > System > Repairs** and do what any Cassist repair says. Then
   remove Cassist in HACS (its three dots, **Remove**), or delete the folder `custom_components/cassist`, and restart
   Home Assistant.
3. On the music computer, remove the pairing, as shown under
   [Old pairings stay on the player](#old-pairings-stay-on-the-player).

If HACS warns that Cassist is still configured, do not select **Ignore**. Select **Go to
integrations** and begin with step 1.

### If you deleted the files first

Home Assistant then reports "Integration cassist not found":

- **The player is still listed in Home Assistant:** do not select "Remove previous
  configurations". Install the same version again, restart, and then follow the three steps
  under [Remove Cassist](#remove-cassist).
- **You have removed it already:** the key is still in the file `cassist.pairings` in the
  folder `.storage`. Remove the pairing on the music computer. The key is useless then,
  also in backups, so you do not have to do anything else.

  If you also want to delete the key, install the same version again, restart, and open
  the window to add a Cassist player. You can close it without pairing. If no Cassist
  player is listed in Home Assistant, Cassist then normally deletes all its old keys, and a
  repair tells you what to check on the music computer. It keeps a file from a newer
  version for at least 90 more days of running, and deletes it only while Cassist stays
  installed; the repair then names that file. You may still delete the folder: the file
  then stays, and removing its pairings on the player makes its keys useless. Do what the
  repair says and select **Done** first: without Cassist's files, Home Assistant cannot
  show its text. Then delete the folder `custom_components/cassist` again, and restart
  Home Assistant.

  If no repair appears, the key may still be there. That happens, for example, while a
  damaged copy of Home Assistant's list of integrations is in `.storage`. Its name begins
  with `core.config_entries.corrupt`. Change nothing in `.storage` by hand, and rely on
  removing the pairing on the music computer.

## What network control risks

**Use the [private installer](private-install.md#network-control) and its command
`lan on`.** Starting the player by hand with network control is possible, but **not
recommended**, because it then runs without the protection of that service. The program that
decodes your music has limits, so a damaged or hostile music file that takes it over cannot
reach the player's secret key or pair a device. It could still read your other files. The
program that plays the sound has limits too, if you use a `plughw:` device. But if that one
is taken over, it could change other files of your user, and what it leaves there may later
run without limits and reach the secret key. Read the security limit in the [player's
guide](local-player.md#pairing-devices) first.

If you start it by hand anyway: only one player can run for your user. So stop the service
with `systemctl --user stop cassist-player`, and start the player by hand as that guide
shows. It ends with its terminal. Afterwards, press Ctrl+C there and run
`systemctl --user start cassist-player`. The service also starts by itself at your next login or
restart.

## What was tried

Installing, updating and both orders of removal were tried with Home Assistant Core
2026.12.2 and 2026.10.4, in a Python environment and with a test player.

In a browser, also in a window as small as a phone, these were tried once with Core
2026.12.2 and the real player: pairing with view only and with control, the buttons, Browse
media, a player that ends and starts again, pairing again, and removal. That was a build
from before the first release, with Home Assistant and the player on one computer, synthetic
music and no real sound.

Once more in a browser, with player and Home Assistant in two separate networks on one
computer, and with a virtual sound card: the buttons, with the sound compared to the files,
and a connection that breaks and comes back.

Once more with the player that the installer had set up, on Debian 13: `lan on`, pairing,
the buttons, a restart of the player, `lan off`, and removal.

Going back to an older version was tried with a player that a test program imitates: a
restored backup with 2026.12.2 and 2026.10.4, an older integration only with 2026.12.2.

Not tried: HACS, the commands that check a download with a release of ours, a player and an
integration of different versions, Operating System, Container, the download of the Python
packages, two separate computers, a real phone, and real sound.
