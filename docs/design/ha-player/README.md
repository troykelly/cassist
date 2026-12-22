# Home Assistant screens for the local player · Gate 1

A design for review, before any interface code exists. It covers pairing, playing,
browsing and what happens when the player does not answer. The boards are drawings,
not captures of Home Assistant. All names, addresses and titles are invented.

It rests on the [local player](../../local-player.md) and on the local player
contract, `api/app-wire/local-player.md`, read at commit `46c4232` of the branch
`ship/cassist/player-contract`. No reviewer has approved this design yet.

## Boards

| Board | Shows |
| --- | --- |
| [01 Pair](01-setup.png) | Address and code, checking, success, paired but not connected |
| [02 Pairing problems](02-setup-problems.png) | Wrong or old code, no answer, not the expected player, uncertain, already set up, no music player |
| [03 Approval](03-approval.png) | Reminder, pairing again, approval ended, access removed |
| [04 Repairs](04-repairs.png) | Player not confirmed, leftover pairing |
| [05 Player](05-player.png) | Playing, paused, stopped, view only |
| [06 Player problems](06-player-problems.png) | Long loading, failed, skipped files, reconnecting, unavailable, access ended |
| [07 Titles](07-titles.png) | Unknown length, long, Japanese and Arabic titles, place in the folder, skipped files |
| [08 Browse](08-browse.png) | Start, folder with tracks, folder of folders, file removed meanwhile |
| [09 Browse limits](09-browse-limits.png) | Folder too long, empty, loading, gone, slow |
| [10 Uncertain command](10-uncertain-command.png) | The message, people, automations, the end of the quiet minute |
| [11 Large text](11-large-text.png) | Three screens with text at 200% |

Each board has an HTML source beside it. To draw them again and update the table of
strings, run `CHROMIUM=/usr/bin/chromium node render.mjs`. It needs Node 22 or later
and an installed Chromium, and downloads nothing.

## Questions for the owner

1. **Will `player pair` print one code that also contains the player's fingerprint?**
   The command does not exist yet. Without the fingerprint, Home Assistant cannot tell
   your player from another device, and a short code would be unsafe.
   *Recommendation: yes. One long code to copy, with the address on its own line.*
2. **During the quiet minute, refuse every automation?** The contract permits one that
   was started by something unrelated, such as a clock. But Home Assistant does not
   tell an integration reliably what started an automation.
   *Recommendation: yes, refuse all. It is at most about a minute after the player
   answers again.*
3. **Refuse chosen music from automations altogether?** It could work until the player
   restarts, and then fail for good.
   *Recommendation: yes, refuse, until the player has lasting names for folders.*
4. **Is a reminder 7 days before the end right?** Approval ends after 30 days, so the
   owner has to pair about once a month. *Recommendation: 7 days now, and later a way
   to renew without a code.*

## Decisions

**Pairing**

- Two fields. The code is hidden like a password, and must never appear in logs,
  diagnostics or saved flow data.
- The privacy sentence comes before the fields: the contract requires it.
- An error that proves nothing was sent says so. After the code may have been sent,
  Home Assistant never sends it again. It says what to remove on the player instead.
- "Not the expected player" has no way to continue anyway.
- Closing the window can leave a pairing behind. A repair then says what to check. It
  also stays after a restart, so its time must be saved before the code is sent.
- Pairing again keeps the entity, its history and its automations. This needs a lasting
  identity for the player. The certificate fingerprint serves, so a player that was set
  up from the start again counts as a new one.
- An ended approval and a removed one look the same on the wire. Home Assistant
  compares the saved end date with its clock. A wrong clock gives the wrong one of two
  texts, and both lead to the same fix.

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
- The attributes in the table below are left out when they do not apply. Those with
  titles are also kept out of the recorder. Home Assistant still records the title of
  the current track, as for any media player.
- Position is sent when the player reports a change, never on a timer.
- View only hides Browse media, because Home Assistant ties playing a file to it and
  every tap would fail.

**Browsing**

- The tree follows the folders of the library, in playing order. Folders are `music`
  with children, so that Home Assistant draws a list and keeps its order. A folder sign
  and a play sign tell the two apart.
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

- `player pair`, a list of pairings with their time, and a command to remove one do not
  exist. The texts for an uncertain pairing depend on all three.
- "No player", "no access" and "access was taken away" are one answer, `not_found`. The
  screens cannot say which it is.
- There is no lasting name for a player other than its certificate, and no name to show.
- After a restart, a player without stored pairings refuses Home Assistant. The user
  then sees "Access was removed", although nobody removed it.
- Before a client may reconnect by itself, the older wording that the contract lists
  must change. Until then there is no "Reconnecting".

## What Home Assistant decides

- All shapes, colours, fonts, icons, button places and sizes. Its card buttons are 40 to
  56 px and its dialog buttons 40 px high, below our aim of 48 px. An integration cannot
  change this.
- Its blue. White on Home Assistant's own light blue `#009ac7` reaches about 3.3:1. The
  boards use a darker blue, so they are easier to read than the real screen.
- The words Idle, Unavailable, Close, "No items", "Media browsing error" and
  "Authentication expired for ...".
- On a stopped card it hides Browse media. It is still there after the three dots.
- On cards narrower than 350 px it hides the position bar.
- Errors while browsing always appear in English, whatever the language.
- How long a message stays, how long titles scroll, and where right-to-left titles start.

These points were read in the source of
[Home Assistant Core 2026.12.2](https://github.com/home-assistant/core/tree/2026.12.2)
and the `dev` branch of its [frontend](https://github.com/home-assistant/frontend) on 22
December 2026. No Home Assistant was run. Read them again when the integration is built.

## Checks

`render.mjs` checks each board for text that overflows or leaves its panel, for text
contrast of at least 4.5:1, icon contrast of at least 3:1, icon buttons and list rows of
at least 48 px outside the card, empty icons and requests to the network. The large text
board enlarges type and is not a test of a real browser at 200%. A real build still needs
tests with a screen reader, a keyboard, real fonts, and Home Assistant itself.

## Text

[strings.json](strings.json) holds every text and is ready to be copied to the
integration. The boards and this table are made from it. A custom integration also needs
the same content, with all references written out, as `translations/en.json`.

For translators:

- Use short, everyday words. Say what happened first, then what to do.
- Keep everything in `{braces}`, `**stars**` and `` `code marks` `` unchanged.
- "Player" is the program that plays the music, "approval" is the permission that ends
  after 30 days, "pair" is the act that gives it. Use one word for each throughout.
- `{date}` and `{time}` are written like 2027-01-21 and 2026-12-22 14:05, because Home
  Assistant does not format them for each reader. Do not write a month name around them.

<!-- strings -->
| Key | English text | Note |
| --- | --- | --- |
| `config.step.user.title` | Pair with a Cassist player |  |
| `config.step.user.description` | On the computer that plays the music, run `{pair_command}`. It shows an address and a code. The code works once, for 5 minutes.<br><br>People who use this Home Assistant will see the names of folders and files in the player's library. | {pair_command} is a command. Never translate it. |
| `config.step.user.data.address` | Address |  |
| `config.step.user.data.code` | One-time code |  |
| `config.step.user.data_description.address` | Copy it from the player, for example {example_address}. | {example_address} is an example address. |
| `config.step.user.data_description.code` | Copy the whole code. It is long because it also proves that this is your player. |  |
| `config.step.user.submit` | Pair | Button. A verb. |
| `config.step.connect.title` | Paired, but not connected |  |
| `config.step.connect.description` | Pairing worked, but Home Assistant could not open the player. Check that it is running, then select **Try again**. |  |
| `config.step.connect.submit` | Try again | Button. Use the same words in the description. |
| `config.step.reauth_expired.title` | Approval has ended |  |
| `config.step.reauth_expired.description` | The approval for {name} ended on {date}. To use the player again, run `{pair_command}` on it and enter the new code here. | {date} is year-month-day. |
| `config.step.reauth_expired.data.address` | Same as `config.step.user.data.address` |  |
| `config.step.reauth_expired.data.code` | Same as `config.step.user.data.code` |  |
| `config.step.reauth_expired.data_description.address` | Same as `config.step.user.data_description.address` |  |
| `config.step.reauth_expired.data_description.code` | Same as `config.step.user.data_description.code` |  |
| `config.step.reauth_expired.submit` | Pair again |  |
| `config.step.reauth_removed.title` | Access was removed |  |
| `config.step.reauth_removed.description` | {name} no longer accepts this Home Assistant. Someone removed its access, or the player was reset. To use the player again, run `{pair_command}` on it and enter the new code here. |  |
| `config.step.reauth_removed.data.address` | Same as `config.step.user.data.address` |  |
| `config.step.reauth_removed.data.code` | Same as `config.step.user.data.code` |  |
| `config.step.reauth_removed.data_description.address` | Same as `config.step.user.data_description.address` |  |
| `config.step.reauth_removed.data_description.code` | Same as `config.step.user.data_description.code` |  |
| `config.step.reauth_removed.submit` | Same as `config.step.reauth_expired.submit` |  |
| `config.step.reconfigure.title` | Pair again |  |
| `config.step.reconfigure.description` | Pair {name} again to renew its approval or to change its address. Run `{pair_command}` on the player and enter the new code here. |  |
| `config.step.reconfigure.data.address` | Same as `config.step.user.data.address` |  |
| `config.step.reconfigure.data.code` | Same as `config.step.user.data.code` |  |
| `config.step.reconfigure.data_description.address` | Same as `config.step.user.data_description.address` |  |
| `config.step.reconfigure.data_description.code` | Same as `config.step.user.data_description.code` |  |
| `config.step.reconfigure.submit` | Same as `config.step.reauth_expired.submit` |  |
| `config.progress.pairing` | Checking the player, then pairing. Keep this window open. | Closing the window does not undo pairing. |
| `config.error.invalid_address` | This address is not valid. Copy it from the player. |  |
| `config.error.invalid_code` | This code is not complete. Copy all of it and paste it again. |  |
| `config.error.code_refused` | The player did not accept this code. It is wrong, too old or already used. Get a new code on the player. | The player does not say which of the three it is. |
| `config.error.cannot_reach` | No answer from this address. Check that the player is running and on your network. The code was not used, so you can paste it again. |  |
| `config.error.not_confirmed` | Could not confirm that this is your player, so nothing was sent to it. Check the address, and the date and time on both devices. | Do not add “trust” or “ignore”. There is no such choice. |
| `config.error.other_player` | This code is from a different player. If you set up the player again from the start, remove it from Home Assistant and add it as new. |  |
| `config.error.still_closed` | The player still does not answer. |  |
| `config.abort.already_configured` | This player is already set up as {name}. The code was not used. To pair it again, open it in Home Assistant and select **Reconfigure**. | “Reconfigure” is a Home Assistant menu item. Use its official translation. |
| `config.abort.pairing_uncertain` | The player's answer was lost, so pairing may have worked or not.<br><br>1. On the player, remove the pairing made at about {time}, if there is one.<br>2. Get a new code on the player.<br>3. Start pairing again. | Keep the numbered lines. {time} is date and time. |
| `config.abort.no_player` | Pairing worked, but the code gives no access to a music player. On the player, remove this pairing. Then run `{pair_command}` and start again. |  |
| `config.abort.update_needed` | Pairing worked, but the player is too old to use with Home Assistant. Update Cassist on the player, then pair again. |  |
| `config.abort.reauth_successful` | Paired again. The new approval ends on {date}. | {date} is year-month-day. |
| `config.abort.reconfigure_successful` | Same as `config.abort.reauth_successful` |  |
| `config.create_entry.default` | Paired. The approval ends on {date}. Home Assistant reminds you 7 days before. | {date} is year-month-day. |
| `issues.approval_ending.title` | Approval for {name} ends on {date} | {date} is year-month-day. |
| `issues.approval_ending.fix_flow.step.confirm.title` | Approval ends soon |  |
| `issues.approval_ending.fix_flow.step.confirm.description` | The approval for {name} ends on {date}. After that, Home Assistant cannot show or control the player. Music that is playing does not stop.<br><br>To renew the approval, pair again with a new code. |  |
| `issues.approval_ending.fix_flow.step.confirm.submit` | Pair again | Button. Opens the pairing form. |
| `issues.approval_ending.fix_flow.abort.pair_again` | Enter the new code in the next window. |  |
| `issues.not_confirmed.title` | Could not confirm {name} |  |
| `issues.not_confirmed.fix_flow.step.confirm.title` | Is this your player? |  |
| `issues.not_confirmed.fix_flow.step.confirm.description` | Something at the address of {name} did not prove that it is your player. Home Assistant sent nothing to it and stopped connecting.<br><br>Check that no other device uses this address, and that the date and time are right on both devices. Then select **Try again**.<br><br>If you set up the player again from the start, remove it from Home Assistant and add it as new. |  |
| `issues.not_confirmed.fix_flow.step.confirm.submit` | Try again |  |
| `issues.pairing_uncertain.title` | A Cassist pairing may be left on the player |  |
| `issues.pairing_uncertain.fix_flow.step.confirm.title` | Check for a leftover pairing |  |
| `issues.pairing_uncertain.fix_flow.step.confirm.description` | Pairing stopped before Home Assistant got an answer. On the player, remove the pairing made at about {time}, if there is one. Then select **Done**. To set up the player, start again with a new code. |  |
| `issues.pairing_uncertain.fix_flow.step.confirm.submit` | Done | Button. Means “I have checked”. |
| `issues.update_needed.title` | {name} needs an update |  |
| `issues.update_needed.description` | The player is too old to use with Home Assistant. Update Cassist on the player. Then open the Cassist integration and reload it. |  |
| `device.player.name` | Cassist player | “Cassist” is a name. Do not translate it. |
| `entity.media_player.player.state_attributes.queue_position.name` | Place in folder | A number, for example 3. |
| `entity.media_player.player.state_attributes.queue_length.name` | Tracks in folder | A number, for example 12. |
| `entity.media_player.player.state_attributes.queue_cut.name` | Folder too long to play in full |  |
| `entity.media_player.player.state_attributes.queue_cut.state.false` | Same as `common.state.no` |  |
| `entity.media_player.player.state_attributes.queue_cut.state.true` | Same as `common.state.yes` |  |
| `entity.media_player.player.state_attributes.skipped_count.name` | Files skipped |  |
| `entity.media_player.player.state_attributes.last_skipped_title.name` | Last file skipped |  |
| `entity.media_player.player.state_attributes.last_skipped_reason.name` | Why it was skipped |  |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.missing` | The file is gone | “It” is the file. |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.no_permission` | The player may not read it | “It” is the file. |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.not_playable` | It is not a music file the player can play | “It” is the file. |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.damaged` | It could not be played and may be damaged | “It” is the file. |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.storage` | The music storage did not answer | “It” is the file. |
| `entity.media_player.player.state_attributes.last_skipped_reason.state.unexpected` | Unexpected problem | “It” is the file. |
| `entity.sensor.status.name` | Status |  |
| `entity.sensor.status.state.working` | Working | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.view_only` | Working, view only | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.skipped` | Some files were skipped | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.unconfirmed` | Last command not confirmed | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.reconnecting` | Reconnecting | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.pair_again` | Access ended, pair again | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.not_confirmed` | Stopped, player not confirmed | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.update_needed` | Player needs an update | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.failed_missing` | Stopped, file is gone | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.failed_no_permission` | Stopped, file may not be read | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.failed_not_playable` | Stopped, not a playable file | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.failed_damaged` | Stopped, file could not be played | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.failed_storage` | Stopped, cannot read the music | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.failed_program` | Stopped, playback program missing | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.failed_output` | Stopped, no sound output | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.failed_system` | Stopped, player's system is too old | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.status.state.failed_unexpected` | Stopped, unexpected problem | Short: it stands on one line of a list. “Stopped” means that playback ended because of a problem. |
| `entity.sensor.approval_ends.name` | Approval ends | Label in front of a date. |
| `exceptions.command_unconfirmed.message` | The player did not confirm in time. The command may still take effect. Check what is playing before you try again. | “May” matters: nobody knows whether it worked. “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.automation_refused.message` | Not done. The last command to this player was not confirmed, so automations are refused for about a minute. This one will not run later by itself. | Do not promise that it will run later. “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.still_checking.message` | Not done. Home Assistant is checking what the player is doing. Try again in a moment. Stop works now. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.command_busy.message` | Not done. The player is busy with an earlier command. Try again in a moment. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.too_slow.message` | Not done. The player took too long. Try again. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.stopped_first.message` | Not started, because the player was told to stop. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.player_closed.message` | Not done. The player is not ready. Check that it is running. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.view_only.message` | Not done. Home Assistant may only view this player. To control it, pair again and allow control on the player. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.nothing_playing.message` | Nothing is playing. Choose music with Browse media. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.track_changed.message` | The track changed before you moved to a new position. Nothing was changed. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.position_refused.message` | The player cannot move to this position. Nothing was changed. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.item_gone.message` | This file or folder is no longer there, or the list is old. Open Browse media again and choose it there. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.no_permission.message` | The player may not read this file or folder. Change its permissions on the player. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.not_playable.message` | The player cannot play this file. Choose another one. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.folder_without_music.message` | This folder has no music files of its own. Open a folder inside it. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.storage_busy.message` | Not started. The player is busy reading files. Try again in a moment. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.storage_failed.message` | The player could not read its music. Check its disk or network storage. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.system_too_old.message` | The player's operating system is too old to open music files. Update it. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.only_own_music.message` | This player plays only its own files. Choose music with Browse media. | “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.folder_cut.message` | The player lists at most 1,024 items of a folder. To see the rest, move some files to other folders. | Write 1,024 as your language does. “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.browse_gone.message` | This folder is no longer there, or the list is old. Open Browse media again. | Home Assistant always shows this one in English. “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.browse_expired.message` | The list became too old while it was loading. Open the folder again. | Home Assistant always shows this one in English. “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.browse_busy.message` | The player is busy with another list. Try again in a moment. | Home Assistant always shows this one in English. “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.browse_slow.message` | The folder took too long to open. Check the player's disk or network storage, then try again. | Home Assistant always shows this one in English. “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.browse_closed.message` | The player cannot show its music now. Check that it is running and can read its disk. | Home Assistant always shows this one in English. “Browse media” is a Home Assistant button. Use its official translation. |
| `exceptions.automation_cannot_choose.message` | An automation cannot start chosen music yet, because the player forgets its list when it restarts. Choose music with Browse media. | “Browse media” is a Home Assistant button. Use its official translation. |
| `common.library_root` | Music on this player | Title of the top folder. |
| `common.folder_cut` | Not everything is shown. Folder too long. | First line of a folder list. Keep it under 45 characters. |
<!-- /strings -->

Drawings and text: Cassist contributors, [CC BY 4.0](../../LICENSE).
