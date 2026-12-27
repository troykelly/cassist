# Home Assistant screens for the local player · Gate 1

A design for review, before any interface code exists. It covers pairing, playing,
browsing and what happens when the player does not answer. The boards are drawings,
not captures of Home Assistant. All names, addresses and titles are invented.

It rests on the [local player](../../local-player.md) and on the local player
contract, `api/app-wire/local-player.md`, read at commit `46c4232` of the branch
`ship/cassist/player-contract`. Gate 1 passed, with
both reviews at different commits: see [review points](#review-points). The reviewers worked
in fresh contexts but came from the same vendor as the author. This was **not** a
cross-vendor review.

**Changed since, 24 December 2026:** a pairing stays valid while it is used. So there is
no reminder and no end date any more, and one text after access has ended, whatever
the reason. Boards 03A, 03D and the entity "Approval ends" show the old plan.

**Changed since, 26 December 2026:** the key of the player counts, the dates of its
certificate do not. So no text sends anybody to check the date and time any more.
Boards 02C, 04A and 04B and the three texts for them below show the old plan.

Still to be checked in a real Home Assistant: how the screens really look, a screen
reader, and the texts [without a board](#texts-without-a-board) at phone width.
`config.abort.no_player_again` and `issues.pairing_uncertain_again` have been reviewed for
usability, but not for visual design.

## Boards

| Board | Shows |
| --- | --- |
| [01 Pair](01-setup.png) | Address and code, checking, success, paired but not connected, a pasted long code |
| [02 Pairing problems](02-setup-problems.png) | Wrong or old code, no answer, not the expected player, uncertain, already set up, no music player, address not valid, address and code do not match, code from a different player |
| [03 Approval](03-approval.png) | Reminder, pairing again, approval ended, access removed |
| [04 Repairs](04-repairs.png) | Player not confirmed, a failed new try, leftover pairing |
| [05 Player](05-player.png) | Playing, paused, stopped, view only |
| [06 Player problems](06-player-problems.png) | Long loading, failed, skipped files, reconnecting, unavailable, access ended, update needed |
| [07 Titles](07-titles.png) | Unknown length, long, Japanese and Arabic titles, Home Assistant set to Arabic |
| [08 Browse](08-browse.png) | Start, folder with tracks, folder of folders, file removed meanwhile |
| [09 Browse limits](09-browse-limits.png) | Folder too long, empty, loading, gone, slow |
| [10 Uncertain command](10-uncertain-command.png) | The message, people, automations, the end of the quiet minute |
| [11 Large text](11-large-text.png) | Three screens with text at 200% |
| [12 Details](12-details.png) | Place in the folder, skipped files |

Each board has an HTML source beside it. To draw them again and update the table of
strings, run `CHROMIUM=/usr/bin/chromium node render.mjs`. With `--table` it updates only the
table. It needs Node 22 or later
and an installed Chromium, and downloads nothing.

## Questions for the owner

1. **During the quiet minute, refuse every automation?** The contract permits one that
   was started by something unrelated, such as a clock. But Home Assistant does not
   tell an integration reliably what started an automation.
   *Recommendation: yes, refuse all. It is at most about a minute after the player
   answers again.*
2. **Refuse chosen music from automations altogether?** It could work until the player
   restarts, and then fail for good.
   *Recommendation: yes, refuse, until the player has lasting names for folders.*
3. **Is a reminder 7 days before the end right?** Approval ends after 30 days, so the
   owner has to pair about once a month. *Recommendation: 7 days now, and later a way
   to renew without a code.*

## Decisions

**Pairing**

- Two fields. The code contains the address, the player's fingerprint and the one-time
  secret, about 220 characters. Without the fingerprint, Home Assistant could not tell
  the player from another device. It compares the address inside with the typed one
  before it sends anything. The code is hidden like a password, and must never appear in logs,
  diagnostics or saved flow data.
- The privacy sentence comes before the fields: the contract requires it.
- An error that proves nothing was sent says so. After the code may have been sent,
  Home Assistant never sends it again. It says what to remove on the player instead.
- "Not the expected player" has no way to continue anyway.
- Closing the window can leave a pairing behind. A repair then says what to check. It must
  also appear after a restart, so Home Assistant saves a mark before it sends the code.
  The repair can be much newer than the pairing, so the text never uses its age.
- Three texts exist twice: pairing uncertain, no music player, and the repair for a leftover
  pairing. The ones that end in `_again` are for a player that is already set up. They lead
  back to Reconfigure and not to adding Cassist again.
- A view-only player offers no buttons, so Home Assistant itself refuses most actions with
  its own words. Our text appears only if the right changes at that moment. It leads to
  Reconfigure, which keeps the entity.
- Pairing again keeps the entity, its history and its automations. This needs a lasting
  identity for the player. The fingerprint of its key serves, so a player that was set
  up from the start again counts as a new one.
- An ended approval and a removed one look the same on the wire. Home Assistant
  compares the saved end date with its clock. It never says who ended the access, because
  it cannot know. Both texts lead to the same fix, and say how to stop the music.
- Texts contain no dates or times, because Home Assistant does not write them in the
  reader's own format there. The exact end is in the entity Approval ends.

**Entities**

| Entity | Purpose |
| --- | --- |
| Media player, named after the device | State, title, position, buttons, browsing |
| Status, diagnostic | The reason, in words, for everything the card cannot say |
| Approval ends, diagnostic | The date |

Status shows the most important thing only: access and connection first, then an
unconfirmed command, then a failure, then skipped files, then view only. It stays
available while the player is not, because that is when people need it.

**States and buttons**

| Player | Home Assistant state | Features offered |
| --- | --- | --- |
| Playing | `playing` | Pause, stop, next, previous, seek, play media, browse |
| Paused | `paused` | Play, stop, next, previous, seek, play media, browse |
| Stopped | `idle` | Stop, play media, browse. No play, because nothing can be resumed |
| Failed | `idle`, title kept | The same as stopped |
| View only | As above | None |
| Not connected, or no snapshot yet | `unavailable` | None |

- Pause and play stay offered in both `playing` and `paused`, so that an action sent at
  the wrong moment is harmless. Home Assistant shows only the one that fits.
- Seek is offered only if the length is known. It names the track that was on screen.
- `media_content_type` is `music`. Artist, album, picture and volume are never set.
  `media_content_id` is not set either, because the player's identifiers must not be
  stored.
- The attributes in the table of texts are left out when they do not apply. Home
  Assistant sorts them by label, so related labels start with the same word. Those with
  titles are also kept out of the recorder. Home Assistant still records the title of
  the current track, as for any media player.
- Position is sent when the player reports a change, never on a timer.
- View only hides Browse media, because Home Assistant ties playing a file to it and
  every tap would fail.

**Browsing**

- The tree follows the folders of the library, in playing order. Home
  Assistant chooses the look from these values:

  | Item | `media_class` | `children_media_class` | Can open | Can play |
  | --- | --- | --- | --- | --- |
  | Folder that is open | `directory` | `music` | Yes | If it has tracks |
  | Folder in a list | `directory` | none | Yes | No |
  | Track | `music` | none | No | Yes |
  | Note about a cut list | `directory` | none | No | No |

  `music` for the children gives a list. `directory` would give tiles. A folder sign and
  a play sign tell folders and tracks apart.
- A folder inside a list has no play sign, because Home Assistant would show that sign
  instead of the folder sign. Open it, and Play is at the top. Play appears only if the
  folder has tracks of its own.
- All pages, at most 16, are fetched before the list is shown. Requests from several
  dashboards wait for each other.
- A cut list says so in its first line. Home Assistant's own line at the end claims that
  items are "incompatible" with the player, which is untrue, so it is not used.

**After an uncertain command**

- One message for the person who acted, and a Status line for everyone. Nothing is sent
  again. Home Assistant asks the player for its state once.
- A person can act as soon as that state has arrived, and can stop at any time.
- Any call that did not clearly come from a person is refused and not kept for later.
  The quiet minute ends after 60 seconds on a live connection, or when the player
  accepts a command from a person. After a restart of Home Assistant it starts again if
  a command may have been left without an answer.
- "Clearly from a person" means a call with a user and no parent. Scripts that a person
  starts by hand may count as automations. This has to be tested in a real Home Assistant.

## Not available

- **Volume and mute.** Use the amplifier or speaker.
- **Pictures, artist and album.** The title is the file name.
- **Starting a chosen album from an automation.** Automations can pause, resume, stop
  and change track.
- **Shuffle, repeat, search, and playing a folder with the folders inside it.**
- **Announcements and other sound from Home Assistant.** The player plays only its own
  files.
- **A sign for slow loading.** The player does not report it. The time may run ahead,
  and jumps back when sound returns.
- **Proof that something is heard.** The player knows what it sent out, not what came out
  of the speaker.

## What the contract or the player cannot support yet

- The commands for pairing are planned, not built. See
  [what the engine must provide](#what-the-engine-must-provide).
- "No player", "no access" and "access was taken away" are one answer, `not_found`. The
  screens cannot say which it is.
- There is no lasting name for a player other than its key, and no name to show.
- Pairings must survive a restart of the player. Otherwise every restart ends with "The
  player refused access". An owner who resets the pairings still sees it.
- Before a client may reconnect by itself, the older wording that the contract lists
  must change. Until then there is no "Reconnecting".

## Texts without a board

These texts have not been seen at phone width:

- The three texts for pairing a player again: `config.abort.pairing_uncertain_again`,
  `config.abort.no_player_again` and `issues.pairing_uncertain_again`.
- Pairing: `config.error.invalid_code`, `config.abort.update_needed`,
  `issues.not_confirmed.title`, `issues.not_confirmed.fix_flow.error.no_answer`,
  `issues.pairing_uncertain.title` and `issues.approval_ending.fix_flow.abort.pair_again`.
- Status: `not_confirmed` and every `failed_*` except `failed_storage`.
- Details: every reason for a skipped file except `damaged`, and "Yes" for a folder that is
  too long.
- Messages under `exceptions`: all except `command_unconfirmed`, `still_checking`,
  `automation_refused`, `automation_cannot_choose`, `item_gone`, `folder_cut`,
  `browse_gone` and `browse_slow`.

## What the engine must provide

The texts name these commands and rely on what they do. A change to one of them needs a
change to the texts.

| Command | Must do |
| --- | --- |
| `cassist-engine player pair` | Say that the names of folders and files become visible. Show the address on its own line and one long one-time code that works for 5 minutes. The pairing may control the player |
| `cassist-engine player pair --view-only` | The same, but the pairing may only view. This is the `read` permission of the contract |
| `cassist-engine player paired` | List the pairings, newest first. Each has an ID, control or view only, when it was made and when it ends |
| `cassist-engine player unpair <ID>` | Remove that pairing, and say which one it was and whether that was saved. If it was not saved, the owner runs it again |
| `cassist-engine player stop` | Stop the music. It exists today and needs no pairing |

The ID is a small whole number, headed "ID" in the list. It never changes and is not used
again, so the wrong pairing cannot be removed if the list changes in between. There can be
gaps. Only a reset, or going back to an old backup, can use old IDs again. The texts say
"ID" and not "code", so that nobody mixes it up with the one-time code.

**The address must be one that Home Assistant can really reach.** It must match the address
in the code, so nobody can correct it by hand later. A computer can have several addresses,
and some work only on the computer itself. So `player pair` must print the right one, or
let the owner choose it before it makes the code.

`failed_program` means that `ffmpeg` or `aplay` could not be started. Installing them helps
if they are missing, which is the usual cause. If they are installed, the player's own log
or installer must tell more. Home Assistant cannot.

**The commands work only for the Linux user who runs the player.** The texts do not say so.
So when someone runs a command from another account, the command itself must say clearly
that this is the wrong user, and which one to use if it can know that.

**With a wrong clock, a pairing can end before its saved date.** The player then refuses
Home Assistant while the saved date is still ahead, and Home Assistant shows the text of 03E:
the pairing "may have been removed or reset". The way out is the same, pairing again. The
engine should warn about a wrong clock in `player pair` and `player paired`.

The code contains no `retryNonce`. Home Assistant makes that itself and keeps it private.

## What Home Assistant decides

- All shapes, colours, fonts, icons, button places and sizes. Its card buttons are 40 to
  56 px and its dialog buttons 40 px high, below our aim of 48 px. An integration cannot
  change this.
- All colours. The boards use its own. Some have less contrast than the 4.5:1 that we
  aim for, and an integration cannot change them:

  | Home Assistant colours | Contrast |
  | --- | --- |
  | White on blue `#009ac7`: card and buttons. The same blue on white: Close | 3.26:1 |
  | White on the grey card of an unavailable player | 4.12:1 |
  | Pause and Play sign in the opened player, light theme | 2.85:1 |
  | Red error text in the trace of an automation, light and dark theme | 4.29:1 and 3.97:1 |
  | Red sign in an error box, light and dark theme | about 3.7:1 and 3.6:1 |
  | The word Warning in the header of a repair, light theme | 1.96:1 |

- Help: there is no such button in windows opened from Repairs.
- Field errors: a red box above the field. The field itself keeps its colours.
- The words Idle, Unavailable, Close, "No items", "Media browsing error" and
  "Authentication expired for ...".
- On a stopped card it hides Browse media. It is still there after the three dots.
- On cards narrower than 350 px it hides the position bar.
- Errors while browsing, and errors in the trace of an automation, always appear in
  English, whatever the language.
- Settings, the three dots and Details in the opened player are for administrators only.
  History is for everyone.
- Repairs: how old one is, who reported it, and the word Warning. All of ours have the
  severity `warning`.
- How long a message stays, how long titles move, and where right-to-left titles start: at
  the left, unless Home Assistant itself is set to a right-to-left language.

These points were read in the source of
[Home Assistant Core 2026.12.2](https://github.com/home-assistant/core/tree/2026.12.2)
and of the [frontend 20261125.5](https://github.com/home-assistant/frontend/tree/20261125.5)
that it pins, on 22 December 2026. No Home Assistant was run. Read them again when the integration is built.

## Checks

`render.mjs` checks each board for text that overflows or leaves its panel, for text
contrast of at least 4.5:1, icon contrast of at least 3:1, icon buttons and list rows of
at least 48 px outside the card, empty icons and requests to the network. It lists Home
Assistant's own colour pairs apart, for text and icons, because the design cannot change
them. It also finds commands that break across lines. The large text
board enlarges type and is not a test of a real browser at 200%. A real build still needs
tests with a screen reader, a keyboard, real fonts, and Home Assistant itself.

## Review points

| Review | Commit | Result |
| --- | --- | --- |
| Usability | `b9389610` | Passed, 8.5 of 10, no mandatory points left |
| Usability, changes only | `b9389610` to `204dd6b8` | Passed, 8.5 of 10 |
| Visual | `b9389610` | 8.5 of 10, one mandatory point open: the text of 04C relied on the age of the repair |
| Visual | `5de9a78a` | Passed, 9 of 10 |

The visual reviewer has not seen the changes from `5de9a78a` to `204dd6b8`. The tables
below list the points of the first round.

Both reviews gave the first version 6.5 of 10 and failed it.

| Usability | Fixed in |
| --- | --- |
| U1 What "run" means, and a long code on a phone | 01A, 02, 03C to 03E |
| U2 Names of the commands to list and remove | 02D, 02F, 04C |
| U3 Title and failed new try, new address | 04A, 04B |
| U4 "Stopped" may be untrue | Status `not_confirmed` |
| U5 Player off: check the player | 01D, 02B, 06D, `player_closed`, `browse_closed` |
| U6 A next step for each failure | 06B, every status `failed_*` |
| U7 How to stop the music without access | 03D, 03E |
| U8 "Someone removed its access" may be untrue | 03E |
| U9 The exact way to Reconfigure | 02E, 04A |
| U10 What to do after a refused automation | 10C |
| U11 "Pairing stopped before" may be untrue | 04C |

| Visual | Fixed in |
| --- | --- |
| V1 Field errors as a box above the field | 02A to 02C, 02G to 02I, 11A |
| V2 Repairs row and line under the title | 03A, 03B, 04A to 04C, 06H |
| V3 No dates in texts | 03A, 03B, 03F, every text |
| V4 The same end date everywhere | 03A, 03D, 06F |
| V5 Header buttons, administrators only | 05A to 05D, 06E, 07A to 07E, 12 |
| V6 The real Details view, sorted labels | 12A, 12B |
| V7 How long titles move | 07B |
| V8 Arabic title at the left, one mirrored example | 07D, 07E |
| V9 The same list with the message on top | 09A, 09F |
| V10 Automation errors marked as schematic | 10C, 10E |

## Text

[strings.json](strings.json) holds every text and is ready to be copied to the
integration. The boards and this table are made from it. A custom integration also needs
the same content, with all references written out, as `translations/en.json`.

For translators:

- Use short, everyday words. Say what happened first, then what to do.
- Keep everything in `{braces}`, `**stars**` and `` `code marks` `` unchanged.
- "Player" is the program that plays the music, "approval" is the permission that ends
  after 30 days, "pair" is the act that gives it. Use one word for each throughout.
- Do not add dates or times to the texts.
- "Music computer" is the computer on which the player runs.

<!-- strings -->
| Key | English text | Note |
| --- | --- | --- |
| `config.step.user.title` | Pair with a Cassist player |  |
| `config.step.user.description` | Open a terminal on the computer that plays the music and run:<br><br>`{pair_command}`<br><br>It shows an address and a code. The code works once, for 5 minutes.<br><br>On a phone? It is easier to open Home Assistant in a browser on the computer where you see the code, and paste it there.<br><br>People who use this Home Assistant will see the names of folders and files in the player's library. | The words in `{…_command}` are commands. Never translate them. Keep each one on its own line. |
| `config.step.user.data.address` | Address |  |
| `config.step.user.data.code` | One-time code |  |
| `config.step.user.data_description.address` | Copy it from the player, for example {example_address}. | {example_address} is an example address. |
| `config.step.user.data_description.code` | Copy and paste the whole code. It is long because it also proves that this is your player. |  |
| `config.step.user.submit` | Pair | Button. A verb. |
| `config.step.connect.title` | Paired, but not connected |  |
| `config.step.connect.description` | Pairing worked, but Home Assistant could not open the player. Check that the music computer is on and the player is running. Then select **Try again**. |  |
| `config.step.connect.submit` | Try again | Button. Use the same words in the description. |
| `config.step.reauth_expired.title` | Approval has ended |  |
| `config.step.reauth_expired.description` | The approval for {name} has ended. To use the player again, open a terminal on the music computer and run:<br><br>`{pair_command}`<br><br>Enter the new code here.<br><br>On a phone? It is easier to open Home Assistant in a browser on the computer where you see the code, and paste it there.<br><br>To stop the music without pairing, run this there:<br><br>`{stop_command}` |  |
| `config.step.reauth_expired.data.address` | Same as `config.step.user.data.address` |  |
| `config.step.reauth_expired.data.code` | Same as `config.step.user.data.code` |  |
| `config.step.reauth_expired.data_description.address` | Same as `config.step.user.data_description.address` |  |
| `config.step.reauth_expired.data_description.code` | Same as `config.step.user.data_description.code` |  |
| `config.step.reauth_expired.submit` | Pair again |  |
| `config.step.reauth_removed.title` | The player refused access |  |
| `config.step.reauth_removed.description` | {name} no longer accepts this Home Assistant. Its pairing may have been removed or reset. To use the player again, open a terminal on the music computer and run:<br><br>`{pair_command}`<br><br>Enter the new code here.<br><br>On a phone? It is easier to open Home Assistant in a browser on the computer where you see the code, and paste it there.<br><br>To stop the music without pairing, run this there:<br><br>`{stop_command}` | “May” matters: Home Assistant does not know why access was refused. |
| `config.step.reauth_removed.data.address` | Same as `config.step.user.data.address` |  |
| `config.step.reauth_removed.data.code` | Same as `config.step.user.data.code` |  |
| `config.step.reauth_removed.data_description.address` | Same as `config.step.user.data_description.address` |  |
| `config.step.reauth_removed.data_description.code` | Same as `config.step.user.data_description.code` |  |
| `config.step.reauth_removed.submit` | Same as `config.step.reauth_expired.submit` |  |
| `config.step.reconfigure.title` | Pair again |  |
| `config.step.reconfigure.description` | Pair {name} again to renew its approval or change its address. To start, open a terminal on the music computer and run:<br><br>`{pair_command}`<br><br>Enter the new code here. If the player moved, replace the address too.<br><br>On a phone? It is easier to open Home Assistant in a browser on the computer where you see the code, and paste it there. |  |
| `config.step.reconfigure.data.address` | Same as `config.step.user.data.address` |  |
| `config.step.reconfigure.data.code` | Same as `config.step.user.data.code` |  |
| `config.step.reconfigure.data_description.address` | Same as `config.step.user.data_description.address` |  |
| `config.step.reconfigure.data_description.code` | Same as `config.step.user.data_description.code` |  |
| `config.step.reconfigure.submit` | Same as `config.step.reauth_expired.submit` |  |
| `config.progress.pairing` | Checking the player, then pairing. Keep this window open. | Closing the window does not undo pairing. |
| `config.error.invalid_address` | This address is not valid. Copy it from the player. | Plain text only: Home Assistant shows stars and code marks as they are. |
| `config.error.invalid_code` | This code is not complete. Copy all of it and paste it again. | Plain text only: Home Assistant shows stars and code marks as they are. |
| `config.error.code_refused` | The player did not accept this code. It is wrong, too old or already used. Get a new one with the command above. | The player does not say which of the three it is. The command stands above the fields. Plain text only: Home Assistant shows stars and code marks as they are. |
| `config.error.cannot_reach` | No answer from this address. Check that the music computer is on, the player is running and both are on your network. The code was not used, so you can paste it again. | Plain text only: Home Assistant shows stars and code marks as they are. |
| `config.error.not_confirmed` | Could not confirm that this is your player, so nothing was sent to it. Check the address, and the date and time on both devices. | Do not add “trust” or “ignore”. There is no such choice. Plain text only: Home Assistant shows stars and code marks as they are. |
| `config.error.other_player` | This code is from a different player. If you set up the player again from the start, remove it from Home Assistant and add it as new. | Plain text only: Home Assistant shows stars and code marks as they are. |
| `config.error.still_closed` | Still no answer. Check the music computer, then try again. | Plain text only: Home Assistant shows stars and code marks as they are. |
| `config.error.address_mismatch` | This address does not belong to the code. The code was not used. Copy both from the player again. | Plain text only: Home Assistant shows stars and code marks as they are. The code contains the address too. The two differ. |
| `config.abort.already_configured` | This player is already set up as {name}. The code was not used. To pair it again, go to **Settings > Devices & services > Cassist**, open the three dots next to the player and select **Reconfigure**. | The bold path uses Home Assistant menu names. Use its official translation. |
| `config.abort.pairing_uncertain` | The player's answer was lost, so pairing may have worked or not. On the music computer:<br><br>1. Run this to see the pairings, newest first:<br>   `{paired_command}`<br>2. If the first one was made just now, remove it with its ID from the list. For ID 3, run:<br>   `{unpair_command} 3`<br>3. Run this to get a new code:<br>   `{pair_command}`<br>   Then add Cassist again. | Keep the numbered lines and the line breaks. The ID is a number, 3 is an example. Do not call it “code”: that word is for the one-time code. |
| `config.abort.no_player` | Pairing worked, but it gives no access to a music player. On the music computer:<br><br>1. Run this to see the pairings, newest first:<br>   `{paired_command}`<br>2. Remove the newest one with its ID from the list. For ID 3, run:<br>   `{unpair_command} 3`<br>3. Run this to get a new code:<br>   `{pair_command}`<br>   Then add Cassist again. | As for pairing_uncertain. |
| `config.abort.update_needed` | Pairing worked, but this version of Cassist is too old to use with Home Assistant. Update Cassist on the music computer, then pair again. |  |
| `config.abort.reauth_successful` | Paired again. The player's page in Home Assistant shows when the new approval ends. |  |
| `config.abort.reconfigure_successful` | Same as `config.abort.reauth_successful` |  |
| `config.abort.pairing_uncertain_again` | The player's answer was lost, so pairing may have worked or not. On the music computer:<br><br>1. Run this to see the pairings, newest first:<br>   `{paired_command}`<br>2. If the first one was made just now, remove it with its ID from the list. For ID 3, run:<br>   `{unpair_command} 3`<br>3. Run this to get a new code:<br>   `{pair_command}`<br>   Then go to **Settings > Devices & services > Cassist**, open the three dots next to the player and select **Reconfigure**. | Used when a player that is already set up is paired again. The bold path uses Home Assistant menu names. |
| `config.abort.no_player_again` | Pairing worked, but it gives no access to a music player. On the music computer:<br><br>1. Run this to see the pairings, newest first:<br>   `{paired_command}`<br>2. Remove the newest one with its ID from the list. For ID 3, run:<br>   `{unpair_command} 3`<br>3. Run this to get a new code:<br>   `{pair_command}`<br>   Then go to **Settings > Devices & services > Cassist**, open the three dots next to the player and select **Reconfigure**. | Used when a player that is already set up is paired again. The bold path uses Home Assistant menu names. |
| `config.create_entry.default` | Paired. Approval usually lasts 30 days. The player's page in Home Assistant shows when it ends, and you get a reminder 7 days before. |  |
| `issues.approval_ending.title` | Approval for {name} ends soon |  |
| `issues.approval_ending.fix_flow.step.confirm.title` | Renew the approval |  |
| `issues.approval_ending.fix_flow.step.confirm.description` | The approval for {name} ends in 7 days or less. The player's page in Home Assistant shows the exact day.<br><br>After that, Home Assistant cannot show or control the player. Music that is playing does not stop.<br><br>To renew the approval, pair again with a new code. |  |
| `issues.approval_ending.fix_flow.step.confirm.submit` | Pair again | Button. Opens the pairing form. |
| `issues.approval_ending.fix_flow.abort.pair_again` | Enter the new code in the next window. |  |
| `issues.not_confirmed.title` | Cannot confirm that {name} is your player |  |
| `issues.not_confirmed.fix_flow.step.confirm.title` | Cannot confirm your player |  |
| `issues.not_confirmed.fix_flow.step.confirm.description` | The device at the saved address did not prove that it is {name}. Home Assistant sent it nothing and stopped connecting.<br><br>- **Same address:** check the date and time on both devices, then select **Try again**.<br>- **New address:** go to **Settings > Devices & services > Cassist**, open the three dots next to the player and select **Reconfigure**.<br>- **Player set up again from the start:** remove it from Home Assistant and add it as new. | The bold path uses Home Assistant menu names. Use its official translation. |
| `issues.not_confirmed.fix_flow.step.confirm.submit` | Try again |  |
| `issues.not_confirmed.fix_flow.error.still_not_confirmed` | Still not confirmed, and nothing was sent. Check the address, date and time, or pair again with Reconfigure. |  |
| `issues.not_confirmed.fix_flow.error.no_answer` | No answer from the saved address. Check that the music computer is on and the player is running. |  |
| `issues.pairing_uncertain.title` | A Cassist pairing may be left on the player |  |
| `issues.pairing_uncertain.fix_flow.step.confirm.title` | Check for a leftover pairing |  |
| `issues.pairing_uncertain.fix_flow.step.confirm.description` | Setting up a player was not finished, so the player may have a pairing that nobody uses. On the music computer:<br><br>1. Run this to see the pairings, newest first:<br>   `{paired_command}`<br>2. If a pairing was made when you tried to set up the player, remove it with its ID from the list. For ID 3, run:<br>   `{unpair_command} 3`<br>3. When it is removed, or if there is none, select **Done**.<br><br>To set up the player, add Cassist again with a new code. | Do not say when the repair appeared: after a restart it can be much newer than the pairing. The ID is a number, 3 is an example. |
| `issues.pairing_uncertain.fix_flow.step.confirm.submit` | Done | Button. Means “I have checked”. |
| `issues.update_needed.title` | {name} needs an update |  |
| `issues.update_needed.description` | This version of Cassist is too old to use with Home Assistant. Update Cassist on the music computer. Then go to **Settings > Devices & services > Cassist**, open the three dots next to the player and select **Reload**. |  |
| `issues.pairing_uncertain_again.title` | A Cassist pairing may be left on the player |  |
| `issues.pairing_uncertain_again.fix_flow.step.confirm.title` | Check for a leftover pairing |  |
| `issues.pairing_uncertain_again.fix_flow.step.confirm.description` | Pairing {name} again was not finished, so the player may have a pairing that nobody uses. On the music computer:<br><br>1. Run this to see the pairings, newest first:<br>   `{paired_command}`<br>2. If a pairing was made when you tried to pair again, remove it with its ID from the list. For ID 3, run:<br>   `{unpair_command} 3`<br>3. When it is removed, or if there is none, select **Done**.<br><br>To pair again, go to **Settings > Devices & services > Cassist**, open the three dots next to the player and select **Reconfigure**. | Used when a player that is already set up is paired again. Do not say when the repair appeared: after a restart it can be much newer than the pairing. The ID is a number, 3 is an example. |
| `issues.pairing_uncertain_again.fix_flow.step.confirm.submit` | Done |  |
| `device.player.name` | Cassist player | “Cassist” is a name. Do not translate it. |
| `entity.media_player.player.state_attributes.queue_position.name` | Folder: track number | Home Assistant sorts these labels by the alphabet. Start all three with the same word, so that they stay together. |
| `entity.media_player.player.state_attributes.queue_length.name` | Folder: tracks in all | Home Assistant sorts these labels by the alphabet. Start all three with the same word, so that they stay together. |
| `entity.media_player.player.state_attributes.queue_cut.name` | Folder: too long to play in full | Home Assistant sorts these labels by the alphabet. Start all three with the same word, so that they stay together. |
| `entity.media_player.player.state_attributes.queue_cut.state.false` | Same as `common.state.no` | Home Assistant sorts these labels by the alphabet. Start all three with the same word, so that they stay together. |
| `entity.media_player.player.state_attributes.queue_cut.state.true` | Same as `common.state.yes` | Home Assistant sorts these labels by the alphabet. Start all three with the same word, so that they stay together. |
| `entity.media_player.player.state_attributes.skipped_count.name` | Skipped files | Start all labels about skipped files with the same word, so that they stay together. |
| `entity.media_player.player.state_attributes.last_skipped_title.name` | Skipped last: file | The file that was skipped last. |
| `entity.media_player.player.state_attributes.last_skipped_reason.name` | Skipped last: reason | Why that file was skipped. |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.missing` | The file is gone | “It” is the file. |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.no_permission` | The player may not read it | “It” is the file. |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.not_playable` | It is not a music file the player can play | “It” is the file. |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.damaged` | It could not be played and may be damaged | “It” is the file. |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.storage` | The music storage did not answer | “It” is the file. |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.unexpected` | Unexpected problem | “It” is the file. |
| `entity.sensor.status.name` | Status |  |
| `entity.sensor.status.state.working` | Working | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.view_only` | Working, view only | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.skipped` | Some files were skipped | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.unconfirmed` | Not confirmed. Check what is playing | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.reconnecting` | No connection. Check that the player is on | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.pair_again` | No access. Pair again | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.not_confirmed` | Not connected. See Repairs | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.update_needed` | Too old. Update Cassist on the music computer | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.failed_missing` | File is gone. Choose another | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.failed_no_permission` | File may not be read. Change its permissions | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.failed_not_playable` | Not a playable file. Choose another | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.failed_damaged` | File could not be played. Choose another | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.failed_storage` | Cannot read the music. Check the disk | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.failed_program` | ffmpeg or aplay did not start. Install both | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. ffmpeg and aplay are names of programs. |
| `entity.sensor.status.state.failed_output` | No sound output. Check the speaker | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.failed_system` | System too old. Update the music computer | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.status.state.failed_unexpected` | Unexpected problem. Choose music again | At most two lines on a phone, about 45 characters. First what is wrong, then what to do. |
| `entity.sensor.approval_ends.name` | Approval ends | Label in front of a date. |
| `exceptions.command_unconfirmed.message` | The player did not confirm in time. The command may still take effect. Check what is playing before you try again. | “May” matters: nobody knows whether it worked. |
| `exceptions.automation_refused.message` | Not done. The player did not confirm an earlier command, so automations are refused for now. This usually ends a minute after the player answers again. Run this one again then, or use the player's buttons. | Do not promise that it will run later. In the trace of an automation, Home Assistant always shows this one in English. |
| `exceptions.still_checking.message` | Not done. Home Assistant is checking what the player is doing. Try again in a moment. Stop works now. |  |
| `exceptions.command_busy.message` | Not done. The player is busy with an earlier command. Try again in a moment. |  |
| `exceptions.too_slow.message` | Not done. The player took too long. Try again. |  |
| `exceptions.stopped_first.message` | Not started, because the player was told to stop. |  |
| `exceptions.player_closed.message` | Not done. The player is not ready. Check that the music computer is on and the player is running. |  |
| `exceptions.view_only.message` | Not done. This pairing is view only. To get control, run {pair_command} on the music computer. Then go to Settings > Devices & services > Cassist, open the three dots next to the player, select Reconfigure and enter the new code. | {pair_command} is a command. Never translate it. The path uses Home Assistant menu names. Use its official translation. |
| `exceptions.nothing_playing.message` | Nothing is playing. Choose music with Browse media. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.track_changed.message` | The track changed before you moved to a new position. Nothing was changed. |  |
| `exceptions.position_refused.message` | The player cannot move to this position. Nothing was changed. |  |
| `exceptions.item_gone.message` | This file or folder is no longer there, or the list is old. Open Browse media again and choose it there. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.no_permission.message` | The player may not read this file or folder. Change its permissions on the music computer. |  |
| `exceptions.not_playable.message` | The player cannot play this file. Choose another one. |  |
| `exceptions.folder_without_music.message` | This folder has no music files of its own. Open a folder inside it. |  |
| `exceptions.storage_busy.message` | Not started. The player is busy reading files. Try again in a moment. |  |
| `exceptions.storage_failed.message` | The player could not read its music. Check its disk or network storage. |  |
| `exceptions.system_too_old.message` | The player's operating system is too old to open music files. Update it. |  |
| `exceptions.only_own_music.message` | This player plays only its own files. Choose music with Browse media. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.folder_cut.message` | The player lists at most 1,024 items of a folder. To see the rest, move some files to other folders. | Write 1,024 as your language does. |
| `exceptions.browse_gone.message` | This folder is no longer there, or the list is old. Open Browse media again. | Home Assistant always shows this one in English. “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.browse_expired.message` | The list became too old while it was loading. Open the folder again. | Home Assistant always shows this one in English. |
| `exceptions.browse_busy.message` | The player is busy with another list. Try again in a moment. | Home Assistant always shows this one in English. |
| `exceptions.browse_slow.message` | The folder took too long to open. Check the player's disk or network storage, then try again. | Home Assistant always shows this one in English. |
| `exceptions.browse_closed.message` | The player cannot show its music now. Check that the music computer is on, the player is running and its disk can be read. | Home Assistant always shows this one in English. |
| `exceptions.automation_cannot_choose.message` | An automation cannot start chosen music yet, because the player forgets its list when it restarts. Choose music with Browse media. | In the trace of an automation, Home Assistant always shows this one in English. “Browse media” is a Home Assistant button. Use its official translation. |
| `common.library_root` | Music on this player | Title of the top folder. |
| `common.folder_cut` | Not everything is shown. Folder too long. | First line of a folder list. Keep it under 45 characters. |
<!-- /strings -->

Drawings and text: Cassist contributors, [CC BY 4.0](../../LICENSE).
