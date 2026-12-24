"""The media player of a room or a group, on top of the router."""

from __future__ import annotations

import asyncio
import math
import re
from collections.abc import Hashable, Iterable, Mapping
from datetime import timedelta
from typing import Any

from homeassistant.components.media_player import (
    SERVICE_PLAY_MEDIA,
    BrowseMedia,
    MediaClass,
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
from homeassistant.helpers import entity_registry as er
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback
from homeassistant.helpers.translation import async_get_translations
from homeassistant.util import dt as dt_util

from ._player_types import Item, RequestFailed
from ._room_entity import RoomEntity, RoomEntry, add_rooms, checked
from ._router import Change, Group, Input, Output, Player, Room
from ._router_wire import Done, Refusal
from .const import DOMAIN
from .entity import is_person
from .errors import browse_error, error, skip_reason
from .runtime import Access

Feature = MediaPlayerEntityFeature
# Pause is always there, so that Core never refuses that of a doorbell automation.
_ALWAYS = Feature.STOP | Feature.PAUSE | Feature.PLAY_MEDIA | Feature.BROWSE_MEDIA | Feature.SELECT_SOURCE
_CAN = {
    "next": Feature.NEXT_TRACK, "previous": Feature.PREVIOUS_TRACK, "repeat": Feature.REPEAT_SET,
    "shuffle": Feature.SHUFFLE_SET,
}
_MAX_POSITION_MS = 604_800_000
_WEB = re.compile(r"https?://", re.IGNORECASE)
_NOTE = f"{DOMAIN}:note"
# An entry of the library. The scope is one start of the engine, or, after "~", the engine itself
# if the ID lasts. Only such a one may be kept in an automation.
_CHOICE = re.compile(rf"{DOMAIN}:(~?[A-Za-z0-9_-]{{1,64}}):([a-z][a-z0-9_]{{0,63}}):([A-Za-z0-9_-]{{1,64}})")


async def async_add_players(
    hass: HomeAssistant, entry: RoomEntry, add: AddConfigEntryEntitiesCallback,
) -> None:
    """Add a player for each room and group."""
    # In the language of the server, like all names in the lists.
    found = await async_get_translations(hass, hass.config.language, "common", {DOMAIN})
    texts = {key.rpartition(".")[2]: text for key, text in found.items()}
    here: dict[str, RoomPlayer] = {}  # those that Home Assistant shows, by the ID of the room
    add_rooms(entry, add, lambda place: [RoomPlayer(entry, place, texts, here)])


class RoomPlayer(RoomEntity, MediaPlayerEntity):
    """One output or one group."""

    _attr_name = None
    _attr_translation_key = "room"
    _attr_media_content_type = MediaType.MUSIC
    _unrecorded_attributes = frozenset({"copy_title", "copy_percent", "last_skipped_title"})

    def __init__(
        self, entry: RoomEntry, place: Output | Group, texts: Mapping[str, str], here: dict[str, RoomPlayer],
    ) -> None:
        self._engine: str = entry.unique_id
        self._texts = texts
        self._here = here
        self._names: dict[str, str | None] = {}
        super().__init__(entry, place)

    # What it shows

    async def async_added_to_hass(self) -> None:
        self._here[self._id] = self
        await super().async_added_to_hass()
        self._tell_joined()

    async def async_will_remove_from_hass(self) -> None:
        """Also before it comes back with another entity ID."""
        self._here.pop(self._id, None)
        self._tell_joined()

    def _tell_joined(self) -> None:
        """The rooms joined with this one name it among their members."""
        room = self._runtime.router.room(self._id)
        for id in room.together if room else ():
            if id != self._id and (other := self._here.get(id)) is not None:
                other._changed()

    def _read(self) -> Hashable:
        """Take over what the lists say; return what tells it apart."""
        router = self._runtime.router
        room = router.room(self._id) if self._runtime.access is Access.LIVE else None
        self._attr_available = room is not None and getattr(room.place, "available", True)
        if not self._attr_available:
            return None
        player, place = room.player, room.place
        files = player.player if player else None
        coming = _coming(player)
        self._attr_state = _state(room, coming)
        self._attr_supported_features = Feature(0) if self._runtime.view_only else _features(room, files)
        self._attr_volume_level = None if place.volume is None else place.volume / 100
        modes = files.modes if files else None
        self._attr_repeat = RepeatMode(modes.repeat) if modes else None
        self._attr_shuffle = modes.shuffle if modes else None
        self._read_sources(room)
        self._read_title(room, files, coming)
        self._attr_group_members = self._members(room)
        self._attr_extra_state_attributes = _attributes(files)
        position = self._read_position(files, self._attr_state is MediaPlayerState.PLAYING)
        return (
            self._attr_state, self._attr_supported_features, self._attr_volume_level, self._attr_repeat, self._attr_shuffle,
            self._attr_source, tuple(self._attr_source_list), self._attr_media_title, self._attr_media_artist,
            self._attr_media_album_name, self._attr_media_duration, tuple(self._attr_group_members or ()),
            tuple(self._attr_extra_state_attributes.items()), position,
        )

    def _read_sources(self, room: Room) -> None:
        """All inputs and mixes by name. Two with one name get a number."""
        nothing = self._texts["source_nothing"]
        names: dict[str, str | None] = {nothing: None}
        for source in self._runtime.router.sources():
            name, number = source.name, 2
            while name in names:
                name, number = f"{source.name} {number}", number + 1
            names[name] = source.id
        self._names = names
        self._attr_source_list = list(names)
        if len(room.sources) > 1:
            self._attr_source = self._texts["source_several"]
        else:
            chosen = room.source.id if room.source else None
            self._attr_source = next((name for name, id in names.items() if id == chosen), None)

    def _read_title(self, room: Room, files: Player | None, coming: bool) -> None:
        self._attr_media_artist = self._attr_media_album_name = None
        if files is None:
            self._attr_media_title = room.source.name if room.source else None
        elif coming:
            self._attr_media_title = files.preparing.title
        else:
            tags, track = files.tags, files.track
            self._attr_media_title = (tags and tags.title) or (track.title if track else None)
            if tags is not None:
                self._attr_media_artist, self._attr_media_album_name = tags.artist, tags.album

    def _read_position(self, files: Player | None, playing: bool) -> Hashable:
        self._attr_media_duration = self._attr_media_position = self._attr_media_position_updated_at = None
        track = files.track if files else None
        if track is None or self._attr_state is MediaPlayerState.IDLE:
            return None
        position = track.position_ms + (track.sample_age_ms if playing else 0)
        if track.duration_ms is not None:
            position = min(position, track.duration_ms)
            self._attr_media_duration = track.duration_ms // 1000
        # Whole seconds, and the moment at which the position was just that.
        seconds, rest = divmod(position, 1000)
        waited = asyncio.get_running_loop().time() - files.received
        self._attr_media_position = seconds
        self._attr_media_position_updated_at = dt_util.utcnow() - timedelta(
            seconds=waited, milliseconds=rest if playing else 0)
        # Not the moment itself: it differs a little each time that it is worked out.
        return track.instance, position, files.received if playing else None

    def _members(self, room: Room) -> list[str] | None:
        if isinstance(room.place, Group):
            return None
        return [self._here[id].entity_id for id in room.together if id in self._here]

    # What it does

    async def _do(self, changes: Iterable[Change]) -> Done:
        """Do all of it once, or raise."""
        return checked(await self._runtime.do(changes))

    def _room(self) -> Room:
        room = self._runtime.router.room(self._id) if self._runtime.access is Access.LIVE else None
        if room is None:
            raise error("player_closed")
        return room

    def _player(self) -> Input:
        if (player := self._room().player) is None:
            raise error("nothing_playing")
        return player

    async def _press(self, action: str, **more: object) -> None:
        await self._do([Change("transport", {"input": self._player().id, "action": action, **more})])

    async def async_media_play(self) -> None:
        """Go on, or start the book that was copied and waits."""
        player = self._player()
        waiting = player.player.preparing
        if player.state in ("playing", "paused") or waiting is None or waiting.state not in ("held", "ready", "failed"):
            await self._press("resume")
        elif not await is_person(self.hass, self._context):
            raise error("automation_cannot_choose")
        else:
            await self._press("play", source={"id": waiting.id})

    async def async_media_pause(self) -> None:
        """Pause. The engine carries requests out in order, so this also holds what is just being started."""
        done = await self._runtime.do(self._runtime.router.pause(self._id))
        if isinstance(done, Refusal) and done.code == "unsupported":
            raise error("live_has_no_pause")
        checked(done)

    async def async_media_stop(self) -> None:
        """Stop a player in all its rooms; live sound only here."""
        await self._do(self._runtime.router.stop(self._id))

    async def async_media_next_track(self) -> None:
        await self._skip("next")

    async def async_media_previous_track(self) -> None:
        await self._skip("previous")

    async def _skip(self, action: str) -> None:
        player = self._player().id
        key = self._context.id if self._context else object(), player, action
        checked(await self._runtime.do_once(
            key, self._id, [Change("transport", {"input": player, "action": action})]))

    async def async_set_repeat(self, repeat: RepeatMode) -> None:
        await self._press("repeat", mode=repeat.value)

    async def async_set_shuffle(self, shuffle: bool) -> None:
        await self._press("shuffle", on=shuffle)

    async def async_media_seek(self, position: float) -> None:
        """Move within the track that is on screen now."""
        track = self._player().player.track
        if track is None:
            raise error("nothing_playing")
        if not math.isfinite(position) or not 0 <= position * 1000 <= _MAX_POSITION_MS:
            raise error("position_refused")
        await self._press("seek", positionMs=round(position * 1000), trackInstance=track.instance)

    async def async_set_volume_level(self, volume: float) -> None:
        """Set the volume, from 0 to 1. Many calls in a row are fine."""
        checked(await self._runtime.set_volume(self._id, round(volume * 100)))

    async def async_volume_up(self) -> None:
        await self._step(1)

    async def async_volume_down(self) -> None:
        await self._step(-1)

    async def _step(self, direction: int) -> None:
        # Core would count from the volume on screen, which follows later. Quick presses would lose steps.
        if (now := self._runtime.volume(self._id)) is None:
            raise error("player_closed")
        wanted = min(100, max(0, now + direction * round(self.volume_step * 100)))
        if wanted != now:
            checked(await self._runtime.set_volume(self._id, wanted))

    async def async_select_source(self, source: str) -> None:
        """Play exactly this source here, or nothing."""
        if source not in self._names:
            raise error("source_gone")
        await self._do(self._runtime.router.choose(self._id, self._names[source]))

    async def async_join_players(self, group_members: list[str]) -> None:
        """Let the others play what this room plays."""
        registry, others = er.async_get(self.hass), []
        for entity_id in group_members:
            entry = registry.async_get(entity_id)
            own = f"{self._engine}_"
            id = entry.unique_id.removeprefix(own) if entry and entry.platform == DOMAIN and entry.unique_id.startswith(own) else None
            if id not in self._runtime.router.lists.outputs:
                raise error("other_computer")
            others.append(id)
        await self._do(self._runtime.router.join(self._id, others))

    async def async_unjoin_player(self) -> None:
        """Fall silent here; the others go on."""
        await self._do(self._runtime.router.leave(self._id))

    async def async_play_media(
        self, media_type: MediaType | str, media_id: str, enqueue: MediaPlayerEnqueue | None = None,
        announce: bool | None = None, **kwargs: Any,
    ) -> None:
        """Play an entry of the library, or an address in the web, in place of what plays here."""
        if media_id == _NOTE:
            raise error("folder_cut")
        if enqueue in (MediaPlayerEnqueue.ADD, MediaPlayerEnqueue.NEXT):
            raise ServiceNotSupported(Platform.MEDIA_PLAYER, SERVICE_PLAY_MEDIA, self.entity_id)
        source = await self._source(media_id)
        if announce or source is None:
            raise error("only_own_music")
        await self._do(self._runtime.router.play(self._id, source))

    async def _source(self, media_id: str) -> dict[str, str] | None:
        if _WEB.match(media_id):
            return {"url": media_id}
        if (match := _CHOICE.fullmatch(media_id)) is None:
            return None
        scope, _, id = match.groups()
        if scope == f"~{self._engine}":
            return {"id": id}
        if not await is_person(self.hass, self._context):
            raise error("automation_cannot_choose")
        if scope != self._runtime.instance:
            raise error("item_gone")
        return {"id": id}

    async def async_browse_media(
        self, media_content_type: MediaType | str | None = None, media_content_id: str | None = None,
    ) -> BrowseMedia:
        """Show one folder of the library."""
        folder = None
        if media_content_id:
            match = _CHOICE.fullmatch(media_content_id)
            if match is None or match[2] != "folder" or match[1] not in (f"~{self._engine}", self._runtime.instance):
                raise browse_error("not_found")
            folder = match[3]
        failed, instance = None, self._runtime.instance
        try:
            page, items = await self._runtime.browse_folder(folder)
        except RequestFailed as err:
            failed = browse_error(err.code)
        else:
            if instance != self._runtime.instance:  # its passing IDs mean nothing any more
                failed = browse_error("lost")
        if failed is not None:
            raise failed from None
        children = [self._entry(item) for item in items]
        if page.truncated:
            children.insert(0, _browse(_NOTE, self._texts["folder_cut"], MediaClass.DIRECTORY, play=False, expand=False))
        shown = _browse(
            media_content_id if folder else "", page.title or self._texts["library_root"],
            MediaClass.DIRECTORY, play=any(item.kind == "track" for item in items) and folder is not None, expand=True)
        shown.children = children
        # A list. "directory" would give tiles.
        shown.children_media_class = MediaClass.MUSIC
        return shown

    def _media_id(self, item: Item) -> str:
        return f"{DOMAIN}:{f'~{self._engine}' if item.lasting else self._runtime.instance}:{item.kind}:{item.id}"

    def _entry(self, item: Item) -> BrowseMedia:
        folder = item.kind == "folder"
        # A folder that could be played here would lose its folder sign.
        return _browse(
            self._media_id(item), item.title, MediaClass.DIRECTORY if folder else MediaClass.MUSIC,
            play=not folder, expand=folder)


def _browse(id: str, title: str, kind: MediaClass, *, play: bool, expand: bool) -> BrowseMedia:
    return BrowseMedia(
        media_class=kind, media_content_id=id, title=title, can_play=play, can_expand=expand,
        media_content_type=MediaClass.DIRECTORY if kind is MediaClass.DIRECTORY else MediaType.MUSIC)


def _coming(player: Input | None) -> bool:
    """A book is copied or its place is looked for, and nothing else sounds meanwhile."""
    if player is None or player.player.preparing is None:
        return False
    return player.finding or (player.player.preparing.state == "copying" and player.state not in ("playing", "paused"))


def _state(room: Room, coming: bool) -> MediaPlayerState:
    if room.playing:
        return MediaPlayerState.PLAYING
    if room.joining or coming or room.waiting or (room.held is not None and room.held.state == "waiting"):
        return MediaPlayerState.BUFFERING
    if room.player is not None and room.player.state == "paused":
        return MediaPlayerState.PAUSED
    return MediaPlayerState.IDLE


def _features(room: Room, files: Player | None) -> Feature:
    features = _ALWAYS
    if isinstance(room.place, Group):
        features |= Feature.VOLUME_SET if room.place.volume is not None else Feature(0)
    else:
        features |= Feature.GROUPING
        if "volume" in room.place.can:
            features |= Feature.VOLUME_SET
    if files is None:
        return features
    can = room.player.can
    for word, feature in _CAN.items():
        if word in can:
            features |= feature
    if can & {"play", "resume", "pause"}:
        features |= Feature.PLAY
    if "seek" in can and files.track is not None and files.track.duration_ms is not None:
        features |= Feature.SEEK
    return features


def _attributes(files: Player | None) -> dict[str, Any]:
    attributes: dict[str, Any] = {}
    if files and (queue := files.queue):
        attributes |= {"queue_position": queue.position, "queue_length": queue.length, "queue_cut": queue.truncated}
    if files and (skipped := files.skipped):
        attributes |= {
            "skipped_count": skipped.count, "last_skipped_title": skipped.last_title,
            "last_skipped_reason": skip_reason(skipped.last_error)}
    if files and (copy := files.preparing):
        # In steps of ten: each new value is a new state for everybody who listens.
        attributes |= {"copy_title": copy.title, "copy_percent": copy.percent and copy.percent // 10 * 10}
    return attributes
