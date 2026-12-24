"""What a room says in words: its status, whether something is wrong, and the way out of a copy."""

from __future__ import annotations

from collections.abc import Hashable

from homeassistant.components.binary_sensor import (
    BinarySensorDeviceClass,
    BinarySensorEntity,
)
from homeassistant.components.button import ButtonEntity
from homeassistant.components.sensor import SensorDeviceClass, SensorEntity
from homeassistant.const import EntityCategory

from ._room_entity import RoomEntity, RoomEntry, checked
from ._router import Change, Output, Room
from ._router_wire import Refusal
from .errors import copy_failure

# In the order of strings.json.
ROOM_STATUSES = [
    "working", "nothing_chosen", "joining", "joining_1", "joining_5", "joining_12", "not_in_sync", "waiting_for_source", "other_app",
    "speaker_gone", "speaker_silent", "loses_sound", "finding", "copying", "copy_held", "copy_ready", "copy_failed_server",
    "copy_failed_space", "copy_failed_disk", "copy_failed_item", "too_much", "unexpected", "not_checked", "unclear",
    "waiting", "not_playing_here", "computer_late", "clock_unsteady", "no_network", "checking",
    "nobody_receives", "check_settings", "wrong_sound",
]
_REASONS = {
    "other_app": "other_app", "unreachable": "speaker_gone", "not_taken": "speaker_silent", "no_capacity": "too_much",
    "network_unavailable": "no_network", "clock_unsteady": "clock_unsteady", "timed_out": "speaker_silent",
    "no_listener": "nobody_receives", "port_in_use": "check_settings", "settings_missing": "check_settings",
    "format_changed": "wrong_sound", "format_unsupported": "wrong_sound",
}
_HEALTH = {
    "ok": "working", "unknown": "not_checked", "gaps": "loses_sound", "unreachable": "speaker_gone",
    "engine_late": "computer_late", "clock_unsteady": "clock_unsteady",
}
_SYNC = frozenset({None, "joining", "adjusting", "in_sync", "unknown"})  # what needs no word of its own


def room_status(room: Room) -> str:
    """Return the most important thing to know, and only that.

    "Working" is said only if the engine says that all is well. Whatever nobody
    knows, and every word that this version does not know, has a text of its own.
    """
    place = room.place
    if not place.available:
        return "speaker_gone"
    if place.connection == "failed":
        return _REASONS.get(place.reason, "speaker_silent")
    if place.reason is not None:
        return _REASONS.get(place.reason, "unexpected")
    if room.joining:
        # The text of a state cannot hold a number, and a wrong one would be worse than none.
        left = place.sync_in_seconds
        return "joining" if left is None else next(
            (f"joining_{minutes}" for minutes in (1, 5, 12) if left <= 60 * minutes - (minutes == 1)), "joining")
    if copy := _copy(room):
        return copy
    if room.player is not None and room.player.state == "failed":
        return _REASONS.get(room.player.reason, "unexpected")
    if room.waiting:
        return "waiting_for_source"
    if (held := room.held) is not None:
        return _REASONS.get(held.reason, "waiting" if held.state == "waiting" else "not_playing_here")
    if place.sync == "out_of_sync":
        return "not_in_sync"
    if place.sync not in _SYNC or place.health not in _HEALTH:
        return "unclear"
    if not room.sources and place.health in ("ok", "unknown"):  # nobody measures a speaker that is not used
        return "nothing_chosen"
    return _HEALTH[place.health]


def _copy(room: Room) -> str | None:
    """What a book that is not there yet does, unless something else sounds."""
    preparing = room.player.player.preparing if room.player else None
    if preparing is None:
        return None
    if preparing.state == "failed":
        return copy_failure(preparing.error)
    return {"copying": "copying", "held": "copy_held", "ready": "copy_ready", "finding": "finding"}.get(preparing.state)


class RoomStatus(RoomEntity, SensorEntity):
    """The reason, in words, for what the card cannot say."""

    _attr_device_class = SensorDeviceClass.ENUM
    _attr_entity_category = EntityCategory.DIAGNOSTIC
    _attr_options = ROOM_STATUSES

    def __init__(self, entry: RoomEntry, place: Output) -> None:
        super().__init__(entry, place, "room_status")

    def _read(self) -> Hashable:
        room = self._now()
        self._attr_available = room is not None
        self._attr_native_value = None if room is None else "checking" if self._runtime.checking else room_status(room)
        return self._attr_native_value


class RoomProblem(RoomEntity, BinarySensorEntity):
    """On if the engine says that something is wrong with this speaker. Unknown stays unknown."""

    _attr_device_class = BinarySensorDeviceClass.PROBLEM
    _attr_entity_category = EntityCategory.DIAGNOSTIC

    def __init__(self, entry: RoomEntry, place: Output) -> None:
        super().__init__(entry, place, "room_problem")

    def _read(self) -> Hashable:
        room = self._now()
        self._attr_available = room is not None
        self._attr_is_on = _problem(room.place) if room else None
        return self._attr_available, self._attr_is_on


def _problem(place: Output) -> bool | None:
    if not place.available or place.connection == "failed":
        return True
    return {"ok": False, "unknown": None}.get(place.health, True)


class CancelCopy(RoomEntity, ButtonEntity):
    """The card has no way to put away a book that only waits."""

    def __init__(self, entry: RoomEntry, place: Output) -> None:
        super().__init__(entry, place, "cancel_copy")

    def _read(self) -> Hashable:
        room = self._now()
        self._attr_available = (
            room is not None and not self._runtime.view_only
            and room.player is not None and room.player.player.preparing is not None
        )
        return self._attr_available

    async def async_press(self) -> None:
        """Do not wait for the book any more; the music goes on."""
        room = self._now()
        if room is None or room.player is None:
            return
        done = await self._runtime.do([Change("transport", {"input": room.player.id, "action": "cancel_preparing"})])
        # Somebody else was quicker, or it began to play: nothing waits any more.
        if not (isinstance(done, Refusal) and done.code == "not_active"):
            checked(done)
