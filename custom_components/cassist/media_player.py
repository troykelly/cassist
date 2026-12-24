"""The player as a Home Assistant media player."""

from __future__ import annotations

import asyncio
import math
from collections.abc import Awaitable, Container, Hashable
from dataclasses import replace
from datetime import timedelta
from typing import Any

from homeassistant.components.media_player import (
    SERVICE_PLAY_MEDIA,
    BrowseMedia,
    MediaPlayerEnqueue,
    MediaPlayerEntity,
    MediaPlayerEntityFeature,
    MediaPlayerState,
    MediaType,
    RepeatMode,
)
from homeassistant.const import Platform
from homeassistant.core import HomeAssistant
from homeassistant.exceptions import ServiceNotSupported
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback
from homeassistant.util import dt as dt_util

from ._player_types import Command, PlayerState, Refused, Reply, Snapshot
from ._room_player import async_add_players
from .browse import NOTE_ID, async_browse, parse
from .entity import CassistEntity, PlayerEntry, is_person
from .errors import command_error, error, refused, skip_reason
from .runtime import Access

# Core must never let Stop wait behind a slow Play.
PARALLEL_UPDATES = 0
async_setup_entry = async_add_players

Feature = MediaPlayerEntityFeature
_STATES = {
    PlayerState.PLAYING: MediaPlayerState.PLAYING,
    PlayerState.PAUSED: MediaPlayerState.PAUSED,
    PlayerState.STOPPED: MediaPlayerState.IDLE,
    PlayerState.FAILED: MediaPlayerState.IDLE,
}
_IDLE = Feature.STOP | Feature.PLAY_MEDIA | Feature.BROWSE_MEDIA
# Play and Pause stay offered together, so that one sent late does no harm.
_ACTIVE = (
    _IDLE
    | Feature.PLAY
    | Feature.PAUSE
    | Feature.NEXT_TRACK
    | Feature.PREVIOUS_TRACK
)
_MAX_POSITION_MS = 604_800_000
# A Stop came while the pause waited for its turn: nothing plays any more.
_STOPPED_FIRST = Reply("error", "cancelled")


async def async_setup_old(
    hass: HomeAssistant,
    entry: PlayerEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    """Add the media player."""
    async_add_entities([CassistPlayer(entry)])


class CassistPlayer(CassistEntity, MediaPlayerEntity):
    """The local player."""

    _attr_name = None
    _attr_media_content_type = MediaType.MUSIC
    # Core records the title of the current track like that of any player.
    _unrecorded_attributes = frozenset({"last_skipped_title", "copy_title", "copy_percent"})

    def __init__(self, entry: PlayerEntry) -> None:
        self._snapshot: Snapshot | None = None
        super().__init__(entry, "player")

    def _read(self) -> Hashable:
        runtime = self._runtime
        snapshot = runtime.snapshot if runtime.access is Access.LIVE else None
        self._snapshot = snapshot
        self._attr_available = snapshot is not None
        self._attr_state = _STATES[snapshot.state] if snapshot else None
        copy = snapshot.preparing if snapshot else None
        coming = self._attr_state is MediaPlayerState.IDLE and copy is not None and copy.state == "copying"
        if coming:
            self._attr_state = MediaPlayerState.BUFFERING
        self._attr_supported_features = _features(snapshot, runtime.copies_first)
        self._attr_extra_state_attributes = _attributes(snapshot)
        self._attr_volume_level = (
            snapshot.volume / 100 if snapshot and snapshot.volume is not None else None
        )
        modes = snapshot.modes if snapshot else None
        self._attr_repeat = RepeatMode(modes.repeat) if modes else None
        self._attr_shuffle = modes.shuffle if modes else None
        track = snapshot.track if snapshot else None
        tags = snapshot.tags if snapshot else None
        self._attr_media_title = (tags and tags.title) or (track.title if track else None)
        self._attr_media_artist = tags.artist if tags else None
        self._attr_media_album_name = tags.album if tags else None
        self._attr_media_duration = None
        self._attr_media_position = None
        self._attr_media_position_updated_at = None
        if coming:
            self._attr_media_title = copy.title
            self._attr_media_artist = self._attr_media_album_name = None
        if track is None or self._attr_state in (MediaPlayerState.IDLE, MediaPlayerState.BUFFERING):
            return _still(snapshot)

        playing = snapshot.state is PlayerState.PLAYING
        position = track.position_ms + (track.sample_age_ms if playing else 0)
        if track.duration_ms is not None:
            position = min(position, track.duration_ms)
            self._attr_media_duration = track.duration_ms // 1000
        # Whole seconds, and the moment at which the position was just that.
        seconds, rest = divmod(position, 1000)
        waited = asyncio.get_running_loop().time() - snapshot.received
        self._attr_media_position = seconds
        self._attr_media_position_updated_at = dt_util.utcnow() - timedelta(
            seconds=waited, milliseconds=rest if playing else 0
        )
        # While playing, each snapshot brings a new position.
        return snapshot if playing else _still(snapshot)

    async def _send(self, command: Command, person: bool) -> None:
        """Send once. Nothing is kept or sent again."""
        await self._done(self._runtime.command(command, person=person))

    async def _done(self, sending: Awaitable[Reply], fine: Container[Reply] = ()) -> None:
        """Wait for the reply, and raise unless it was accepted or is ``fine``."""
        try:
            reply = await sending
        except Refused as err:
            failed = refused(err)
        else:
            failed = None if reply in fine else command_error(reply, copies_first=self._runtime.copies_first)
        if failed is not None:
            raise failed from None

    async def _press(self, command: Command) -> None:
        # Core sets the context right before the call; read it before waiting.
        await self._send(command, await is_person(self.hass, self._context))

    async def async_media_play(self) -> None:
        """Resume, or start what was copied and waits."""
        if (waiting := _waiting(self._snapshot)) is None:
            await self._press(Command("resume"))
        elif not await is_person(self.hass, self._context):
            raise error("automation_cannot_choose")
        else:
            await self._send(Command("play", id=waiting), True)

    async def async_media_pause(self) -> None:
        """Pause, or keep a book that is copied from starting by itself.

        If nothing plays, the player rejects the pause and still heeds it. That is
        no error: a book may have been chosen just now, and nobody knows of it yet.
        """
        waits = self._runtime.copies_first and self._attr_state in (
            MediaPlayerState.IDLE,
            MediaPlayerState.BUFFERING,
        )
        person = await is_person(self.hass, self._context)
        await self._done(
            self._runtime.command(Command("pause"), person=person),
            fine=(_STOPPED_FIRST, Reply("rejected", "not_active")) if waits else (_STOPPED_FIRST,),
        )

    async def async_media_stop(self) -> None:
        """Stop. Waits for no other call."""
        await self._press(Command("stop"))

    async def async_media_next_track(self) -> None:
        """Go to the next track."""
        await self._press(Command("next"))

    async def async_media_previous_track(self) -> None:
        """Go to the previous track."""
        await self._press(Command("previous"))

    async def async_set_repeat(self, repeat: RepeatMode) -> None:
        """Repeat the folder, one track or nothing."""
        await self._press(Command("repeat", mode=repeat.value))

    async def async_set_shuffle(self, shuffle: bool) -> None:
        """Play the files of the folder in any order, or in their own."""
        await self._press(Command("shuffle", on=shuffle))

    async def async_set_volume_level(self, volume: float) -> None:
        """Set the volume, from 0 to 1. Many calls in a row are fine."""
        person = await is_person(self.hass, self._context)
        await self._done(self._runtime.set_volume(round(volume * 100), person=person))

    async def async_volume_up(self) -> None:
        """Go one step up."""
        await self._step(1)

    async def async_volume_down(self) -> None:
        """Go one step down."""
        await self._step(-1)

    async def _step(self, direction: int) -> None:
        # Core would count from the volume on screen, which follows a second
        # later. So quick presses would lose steps.
        person = await is_person(self.hass, self._context)
        if (now := self._runtime.volume) is None:
            raise error("player_closed")
        wanted = min(100, max(0, now + direction * round(self.volume_step * 100)))
        if wanted != now:
            await self._done(self._runtime.set_volume(wanted, person=person))

    async def async_media_seek(self, position: float) -> None:
        """Move within the track that is on screen now."""
        track = self._snapshot.track if self._snapshot else None
        if track is None:
            raise error("nothing_playing")
        if not math.isfinite(position) or not 0 <= position * 1000 <= _MAX_POSITION_MS:
            raise error("position_refused")
        await self._press(
            Command(
                "seek",
                position_ms=round(position * 1000),
                track_instance=track.instance,
            )
        )

    async def async_play_media(
        self,
        media_type: MediaType | str,
        media_id: str,
        enqueue: MediaPlayerEnqueue | None = None,
        announce: bool | None = None,
        **kwargs: Any,
    ) -> None:
        """Play a file or folder that a person chose in Browse media."""
        if media_id == NOTE_ID:
            # A tap on the note about a cut list arrives as a call to play it.
            raise error("folder_cut")
        choice = parse(media_id)
        if announce or choice is None:
            raise error("only_own_music")
        if enqueue in (MediaPlayerEnqueue.ADD, MediaPlayerEnqueue.NEXT):
            raise ServiceNotSupported(
                Platform.MEDIA_PLAYER, SERVICE_PLAY_MEDIA, self.entity_id
            )
        if not await is_person(self.hass, self._context):
            raise error("automation_cannot_choose")
        if choice.instance != self._runtime.instance:
            raise error("item_gone")
        await self._send(Command("play", id=choice.id), True)

    async def async_browse_media(
        self,
        media_content_type: MediaType | str | None = None,
        media_content_id: str | None = None,
    ) -> BrowseMedia:
        """Show one folder."""
        return await async_browse(self.hass, self._runtime, media_content_id)


def _still(snapshot: Snapshot | None) -> Snapshot | None:
    """Leave out the times, which mean nothing while the position stands still."""
    if snapshot is None:
        return None
    track = snapshot.track
    return replace(
        snapshot, received=0.0, track=track and replace(track, sample_age_ms=0)
    )


def _features(snapshot: Snapshot | None, copies_first: bool) -> Feature:
    if snapshot is None or not snapshot.control_allowed:
        return Feature(0)
    features = _playback_features(snapshot, copies_first)
    # An older player has neither.
    if snapshot.volume is not None:
        features |= Feature.VOLUME_SET
    # Also during a book, to which they do not apply: without the feature, Core would
    # refuse an automation. The player keeps both for the next folder.
    if snapshot.modes is not None:
        features |= Feature.REPEAT_SET | Feature.SHUFFLE_SET
    return features


def _playback_features(snapshot: Snapshot, copies_first: bool) -> Feature:
    if snapshot.state not in (PlayerState.PLAYING, PlayerState.PAUSED):
        idle = _IDLE if _waiting(snapshot) is None else _IDLE | Feature.PLAY
        # Without Pause, Core would drop that of a doorbell automation, and a book
        # would start, also one that was chosen just before.
        return idle | Feature.PAUSE if copies_first else idle
    if snapshot.track is None or snapshot.track.duration_ms is None:
        return _ACTIVE
    return _ACTIVE | Feature.SEEK


def _waiting(snapshot: Snapshot | None) -> str | None:
    """The item that Play starts, or copies again, while nothing else is there to resume."""
    if snapshot is None or snapshot.state in (PlayerState.PLAYING, PlayerState.PAUSED):
        return None
    copy = snapshot.preparing
    return None if copy is None or copy.state == "copying" else copy.id


def _attributes(snapshot: Snapshot | None) -> dict[str, Any]:
    attributes: dict[str, Any] = {}
    if snapshot and (queue := snapshot.queue):
        attributes["queue_position"] = queue.position
        attributes["queue_length"] = queue.length
        attributes["queue_cut"] = queue.truncated
    if snapshot and (skipped := snapshot.skipped):
        attributes["skipped_count"] = skipped.count
        attributes["last_skipped_title"] = skipped.last_title
        attributes["last_skipped_reason"] = skip_reason(skipped.last_error)
    if snapshot and (copy := snapshot.preparing):
        attributes["copy_title"] = copy.title
        attributes["copy_percent"] = copy.percent
    return attributes
