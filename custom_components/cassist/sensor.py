"""Status and the end of the approval. Both stay available without the player."""

from __future__ import annotations

from collections.abc import Hashable
from typing import TYPE_CHECKING

from homeassistant.components.sensor import SensorDeviceClass, SensorEntity
from homeassistant.const import EntityCategory
from homeassistant.core import HomeAssistant
from homeassistant.helpers.entity_platform import AddConfigEntryEntitiesCallback
from homeassistant.util import dt as dt_util

from ._player_types import PlayerState
from .entity import CassistEntity, PlayerEntry
from .errors import copy_failure, failure
from .runtime import Access

if TYPE_CHECKING:
    from .runtime import PlayerRuntime

PARALLEL_UPDATES = 0

STATUSES = [
    "working",
    "view_only",
    "skipped",
    "unconfirmed",
    "copying",
    "copy_held",
    "copy_ready",
    "copy_ready_browse",
    "copy_failed_server",
    "copy_failed_space",
    "copy_failed_disk",
    "copy_failed_item",
    "reconnecting",
    "pair_again",
    "not_confirmed",
    "update_needed",
    "no_answer",
    "failed_missing",
    "failed_no_permission",
    "failed_not_playable",
    "failed_damaged",
    "failed_storage",
    "failed_program",
    "failed_output",
    "failed_system",
    "failed_unexpected",
]
_ENDED = {
    Access.EXPIRED: "pair_again",
    Access.REMOVED: "pair_again",
    Access.NOT_CONFIRMED: "not_confirmed",
    Access.UPDATE_NEEDED: "update_needed",
    Access.NO_ANSWER: "no_answer",
}


def status(runtime: PlayerRuntime) -> str:
    """Return the most important thing to know, and only that."""
    if ended := _ENDED.get(runtime.access):
        return ended
    snapshot = runtime.snapshot
    if runtime.access is not Access.LIVE or snapshot is None:
        return "reconnecting"
    if runtime.unconfirmed:
        return "unconfirmed"
    copy = snapshot.preparing
    failed = snapshot.state is PlayerState.FAILED
    # The player will soon try again, with the copy.
    if copy is not None and copy.state == "copying":
        return "copying"
    if copy is not None and copy.state == "failed" and (runtime.copy_failed_last or not failed):
        return copy_failure(copy.error)
    if failed:
        return failure(snapshot.error)
    if copy is not None:
        if copy.state == "held":
            return "copy_held"
        if snapshot.control_allowed:
            # While other music plays or is paused, Play belongs to that.
            return "copy_ready" if snapshot.state is PlayerState.STOPPED else "copy_ready_browse"
    if snapshot.skipped is not None:
        return "skipped"
    return "working" if snapshot.control_allowed else "view_only"


async def async_setup_entry(
    hass: HomeAssistant,
    entry: PlayerEntry,
    async_add_entities: AddConfigEntryEntitiesCallback,
) -> None:
    """Add both sensors."""
    async_add_entities([StatusSensor(entry), ApprovalSensor(entry)])


class StatusSensor(CassistEntity, SensorEntity):
    """The reason, in words, for what the card cannot say."""

    _attr_device_class = SensorDeviceClass.ENUM
    _attr_entity_category = EntityCategory.DIAGNOSTIC
    _attr_options = STATUSES

    def __init__(self, entry: PlayerEntry) -> None:
        super().__init__(entry, "status")

    def _read(self) -> Hashable:
        self._attr_native_value = status(self._runtime)
        return self._attr_native_value


class ApprovalSensor(CassistEntity, SensorEntity):
    """The day the approval ends. For a time, Home Assistant shows only "Next month"."""

    _attr_device_class = SensorDeviceClass.DATE
    _attr_entity_category = EntityCategory.DIAGNOSTIC

    def __init__(self, entry: PlayerEntry) -> None:
        super().__init__(entry, "approval_ends")

    def _read(self) -> Hashable:
        self._attr_native_value = dt_util.as_local(self._runtime.expires).date()
        return self._attr_native_value
