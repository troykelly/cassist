# Cassist in Home Assistant

The Cassist integration shows every room and every group of Cassist as a media player: what
plays, where it is in the track, buttons, volume and Browse media. You can join rooms and
choose what each one plays. Home Assistant talks to Cassist directly on your network. It
needs no account and no cloud.

You need Home Assistant 2026.10.4 or newer, and Cassist in the same version on the computer
that plays. [Install Cassist](#install) says how to get both. Until the first version is on
the [releases page](https://github.com/troykelly/cassist/releases), there is only [a trial of
one commit](#a-trial-of-one-commit).

Network control must be on. The installer [switches it on](private-install.md#network-control).

> **From an earlier version?** It showed one player for everything. That player, its "Cancel
> copy" and "Approval ends" are removed when the new version starts, and your pairing stays.
> Set each automation, dashboard and voice assistant that used the old player to the player of
> a room.

## Install

### Before you start

- Make a backup of Home Assistant, and keep a copy of it somewhere else.
- Home Assistant must reach the address and port that you give to `lan on`, or to the player
  with `--lan-address`. If the computer that plays has a firewall, allow that TCP port from your
  home network only. **Never forward the port in your router**, and never open it to the
  internet.
- **Turn network control on with the installer.** Starting the player by hand instead is not
  recommended: a harmful music file could then do more. Play only files from sources that you
  trust, and read [what network control risks](#what-network-control-risks) first.
- Home Assistant needs the internet when you first add Cassist, because it then downloads
  the Python packages that Cassist needs. It needs them again in a new container, and
  after an update of Home Assistant on Operating System.

### From a release

First install Cassist on the computer that plays: see the [installer's guide](private-install.md#from-a-release).

Then switch network control on, in the folder of the release:

```sh
./install lan on --address 192.168.1.20
```

Use the address of that computer in your home network: `ip -4 address` lists them. The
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
5. [Pair Cassist](#pair-cassist).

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
   [pair Cassist](#pair-cassist).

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
until you remove it in Cassist. After that, Home Assistant asks you to pair again.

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

**Begin with a pairing that may only look**: choose that on Cassist's web page when you make
the code. When the titles and rooms look right, [pair again](#pair-again) with "May control".

## Pair Cassist

**Your browser will probably warn you** when you open Cassist's web page, because it cannot
check that this is really your Cassist. Continue only if you are at home, trust the people in
your network, and the address is exactly the one that Cassist showed after the installation.
If you do not have that address, do not continue: ask the person who installed Cassist.
[How to go on](#if-your-browser-warns-you)

1. Open Cassist's web page. Its address is the one that Cassist showed after the installation.
   Your browser may have it as a bookmark. If you do not have the address, ask the person who
   installed Cassist.
2. Go to **Settings**, **Paired devices**, and select **Add Home Assistant**. It shows an
   address and a code. The code works once, for 5 minutes. Do not share it.
3. In Home Assistant, go to **Settings > Devices & services**, select **Add integration** and
   choose **Cassist**.
4. Copy the address and the whole code into the form, then select **Pair**. On a phone, it is
   easier to do all of this in a browser on one computer.
5. Home Assistant then asks for names and rooms. You can select **Skip and finish**: Cassist
   is paired.

**If no browser can open the web page,** make the code on the computer that plays, as the user
who runs Cassist: `cassist-engine player pair`, or `cassist-engine player pair --view-only` to
look without control.

On the page **Settings > Devices & services > Cassist**, the name of your Cassist appears in
two lines, each with three dots at its end. This guide always means **the upper three dots**.
The menu of the lower line has no **Reload**, **Reconfigure** or **Delete**.

If adding Cassist right after removing it shows an unknown error, wait a moment and try again.

If your browser closed or lost its connection while Cassist was being added, look under
**Settings > Devices & services > Cassist**. If Cassist is there but does not work, open the
upper three dots beside its name and select **Reload**. If it is not there, add it again with a
new code. If a repair says that a pairing may be left, do what it says.

### If your browser warns you

Continue only if you are at home, trust the people in your network, and the address is exactly
the one that Cassist showed after the installation. If you do not have that address, do not
continue: ask the person who installed Cassist.

The buttons differ. Look for "Advanced" or "Show Details", then "Proceed", "Continue" or "visit
this website". If your browser has no such button, use another one.

## Pair again

A pairing stays valid while it is used. It ends 90 days after the last use, or when you remove
it.

To change between looking only and control, make a new code on Cassist's web page as above.
Then go to **Settings > Devices & services > Cassist**, open the upper three dots beside the
name of this Cassist and select **Reconfigure**.

If Home Assistant already asks you to pair again, answer that request. On **Settings > Devices
& services** it appears under **Discovered**, with the name of this Cassist and a
**Reconfigure** button. If you had opened a window to pair again and left it, the request can
take about 5 minutes longer.

Give the computer that plays a fixed address, for example with a reservation in your router. If
the address changes anyway, see [network control](private-install.md#network-control) first.
Then make a new code, select **Reconfigure** as above, and enter the new address and code.

## What you see

| Entity | Shows |
| --- | --- |
| Media player, one for each room and group | What plays there, the buttons, the volume, and your music under Browse media |
| Status, one for each room | In words, how the room is and, if something is wrong, what to do |
| Problem, one for each room | On if Cassist knows of something wrong with the speaker. "Unknown" means that nobody has checked |
| Cancel copy, one for each room | A button that cancels the copy of a book or an episode from a music server |
| Status of Cassist itself | Whether Home Assistant is connected to it, and what to do if not |

You can add the players to a dashboard. A room that Cassist no longer has stays in Home
Assistant as "unavailable", so that your areas and automations do not lose it.

- **Choose music** with Browse media, the icon with a triangle, or choose something that already
  plays elsewhere under **Source**. "Nothing" silences the room. If a room gets sound from more
  than one source, it says "Several sources".
- **Join rooms** with the button for joining on the player. The others then play what this room
  plays. A speaker can need some minutes to come in at the right moment, and is silent until
  then. Status says so. Rooms of two different Cassist computers cannot be joined.
- **Pause, Next and Previous act on the music**, so on all rooms that play it. **Stop** ends the
  music in all of them too. To silence only one room, take it out of the group, or choose
  "Nothing" as its source.
- **Live sound cannot be paused.** Use Stop: it silences only this room. If music and live sound
  play in one room, Pause stops only the music, and the room stays "playing". In a Google speaker
  group, Stop for live sound in one speaker silences the whole group. Home Assistant cannot show
  a note about either.
- **Buttons appear only if they work** for what plays now. There is no button to mute, and
  "add to queue" is not offered.
- **The slider does not protect your ears or speakers.** Turn down the amplifier too before you
  try something new.
- With a pairing that may only look there are no buttons and no slider. The position bar is still
  shown, but you cannot move it.

If you remove the pairing in Cassist, Status can first say that there is no connection. It says
"No access. Pair again" as soon as Cassist has refused Home Assistant once. That usually takes a
few seconds, and up to about a minute and a half if the connection was lost several times just
before.

If Status says that the versions do not match, update both sides, then restart Home Assistant.
In some cases Home Assistant also finds an updated Cassist by itself, within about 25 minutes.

If Status says there is no answer and asks you to reload, check the computer that plays first.
Then go to **Settings > Devices & services > Cassist**, open the upper three dots beside the
name of this Cassist and select **Reload**.

## Who can see your names and titles

Everyone who uses this Home Assistant can see the names of your folders and files. For what
plays, it shows the title, artist and album that the file itself names, or else the name of the
file, and keeps them in its history. A pairing that may only look hides the buttons and Browse
media on the screen, but it does not keep names secret: Home Assistant's action
`media_player.browse_media` can still read them, also in automations.

If you connect Cassist to an [Audiobookshelf server](local-player.md#audiobookshelf), the same is
true for the titles of your books and podcasts. The one that plays stays in the history. So does
one that you chose and that was copied while nothing else played, even if it never played.

## Books and episodes from a music server

A book or an episode is copied when somebody plays it for the first time. For a long book that
can take minutes. **It starts by itself when the copy is ready.** What plays now goes on until
then. If nothing plays, the player shows "Buffering" and the title meanwhile. Status says how it
stands.

- **A pause stops it from starting by itself,** also one from an automation, for example at the
  doorbell. So does a copy that takes longer than 15 minutes. Status then says "Copy ready" once
  it is done: choose the book again, or select Play if nothing else is playing or paused.
- **Automations cannot start the waiting book.** If one runs Play for this room, or for a whole
  area, while a copy waits and nothing else is playing or paused, it gets an error and its script
  stops there. To go on anyway, add `continue_on_error: true` to that step.
- Home Assistant's own voice command for pause works only while something plays. While a book is
  copied and nothing plays, use Pause in an automation, or select **Cancel copy**.
- **Tapped the wrong book?** Choose something else, or select **Cancel copy** on the page of the
  room. It leaves other music alone. Stop ends the copy too, and the music with it.
- If the copy fails, Status says why.

Playing a whole book or episode begins where the owner of the server account stopped, or at the
start if it is finished. Home Assistant does not change that place.

## If a command gets lost

A command can get lost on the way, or its answer can. Home Assistant then asks Cassist whether it
was done. If it was not, Home Assistant sends it once more, unless you have asked for something
newer. "Next" never skips two tracks because of this.

If there is no answer after some seconds, Home Assistant says that it is not sure. Check what is
playing before you try again. An automation gets this as an error.

If Status says "Not sure, checking", Home Assistant has missed something and asks for everything
again. What it shows may be some seconds old until then.

## Stop does nothing while there is no connection

If the network breaks, Home Assistant can still show a room as playing for up to about half a
minute. The music goes on.

While a media player is "unavailable", Home Assistant drops every command to it, also Stop, and
shows no error. Stop the music on Cassist's web page instead, or turn off the speaker.

## Automations that start music

An automation can pause, go on, stop, change the track or the volume, join rooms and choose a
source. It can also play:

- **an address that begins with `http`**, for example of a radio station. For an address in your
  own home, allow it first on Cassist's web page, under **Settings**, **Allowed addresses at
  home**.
- **some entries of Browse media.** Others get a new place in the list whenever Cassist starts.
  An automation that plays one of those gets an error that says so.

Announcements are not possible yet.

**An entry that you choose in the editor is saved there with its name.** The name is then in the
script or automation, in its traces, and in backups of Home Assistant. The integration cannot
prevent this.

Apple Home, voice devices and phone calls count as automations here, because Home Assistant does
not say which person it was. A script that you start counts as you for its first 5 seconds.

## Old pairings stay in Cassist

Backups of Home Assistant contain the key that controls your Cassist. Keep them private. If you
pair again, Home Assistant deletes the old key once the new one has worked for about a minute. If
you remove the integration, Home Assistant normally deletes its own copy of the key. Older backups
still contain it.

**The sure way to make a key useless is to remove its pairing.** Open Cassist's web page, go to
**Settings**, **Paired devices**, and remove the entry there. Look at when it was paired and last
used, so that you do not remove one that is in use. A pairing that nobody removes ends by itself
90 days after its last use.

If Home Assistant found its list of integrations damaged, it keeps a copy in its `.storage`
folder, with a name that begins with `core.config_entries.corrupt`. While that copy is there,
Cassist keeps all old keys, also those that you replaced by pairing again, so that everything
still works if you restore the list. Cassist does not delete the copy, and you do not have to.
Home Assistant's own repair, "Storage corruption detected", says what you can do. If the copy is
gone afterwards, restart Home Assistant: Cassist deletes the unused keys about a minute after it
has connected. If no Cassist is left in Home Assistant, open the window to add one instead.
Removing a Cassist normally still deletes its keys at once.

Home Assistant cannot delete the key at once if the file with it was damaged, came from a newer
version or could not be read. Then a copy stays in its `.storage` folder. Home Assistant can only
clean it up after you have removed every Cassist from it. Then it normally deletes the copy soon,
but keeps a file from a newer version for at least 90 more days of running. That file is deleted
only while the integration stays installed. If Home Assistant restarts before that, it goes on
when a Cassist is set up or someone opens the window to add one.

## Diagnostics

What Cassist adds to the diagnostics file is the state of the connection and of Cassist,
counts and delays: no titles, addresses, codes or keys. Home Assistant adds facts about
itself and its open repairs. Those can contain the name that you gave Cassist or a room.

## Remove Cassist

**Remove Cassist in Home Assistant first, then the files, also with HACS.** Home
Assistant deletes the key only while Cassist is installed.

1. Go to **Settings > Devices & services > Cassist**, open the upper three dots beside
   its name and select **Delete**. Do this for every Cassist there.
2. Look under **Settings > System > Repairs** and do what any Cassist repair says. Then
   remove Cassist in HACS (its three dots, **Remove**), or delete the folder `custom_components/cassist`, and restart
   Home Assistant.
3. Remove the pairing in Cassist, as shown under
   [Old pairings stay in Cassist](#old-pairings-stay-in-cassist).

If HACS warns that Cassist is still configured, do not select **Ignore**. Select **Go to
integrations** and begin with step 1.

### If you deleted the files first

Home Assistant then reports "Integration cassist not found":

- **Cassist is still listed in Home Assistant:** do not select "Remove previous
  configurations". Install the same version again, restart, and then follow the three steps
  under [Remove Cassist](#remove-cassist).
- **You have removed it already:** the key is still in the file `cassist.pairings` in the
  folder `.storage`. Remove [the pairing in Cassist](#old-pairings-stay-in-cassist). The key is useless then,
  also in backups, so you do not have to do anything else.

  If you also want to delete the key, install the same version again, restart, and open
  the window to add Cassist. You can close it without pairing. If no Cassist
  is listed in Home Assistant, the integration then normally deletes all its old keys, and a
  repair tells you what to check in Cassist. It keeps a file from a newer
  version for at least 90 more days of running, and deletes it only while Cassist stays
  installed; the repair then names that file. You may still delete the folder: the file
  then stays, and removing its pairings in Cassist makes its keys useless. Do what the
  repair says and select **Done** first: without Cassist's files, Home Assistant cannot
  show its text. Then delete the folder `custom_components/cassist` again, and restart
  Home Assistant.

  If no repair appears, the key may still be there. That happens, for example, while a
  damaged copy of Home Assistant's list of integrations is in `.storage`. Its name begins
  with `core.config_entries.corrupt`. Change nothing in `.storage` by hand, and rely on
  removing the pairing in Cassist.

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

**This version, with rooms, was tried only with an engine that a test program imitates**, with
Home Assistant Core 2026.12.2 and 2026.10.4 in a Python environment. Not tried: rooms with the
real Cassist, in a browser, or with a real speaker.

The version before it, with one player, was also tried in a browser with the real player and
without real sound, and with the player that the installer had set up on Debian 13.

Going back to an older version was tried with a player that a test program imitates: a
restored backup with 2026.12.2 and 2026.10.4, an older integration only with 2026.12.2.

Also not tried: HACS, the commands that check a download with a release of ours, a player and an
integration of different versions, Operating System, Container, the download of the Python
packages, two separate computers, a real phone, and real sound.
