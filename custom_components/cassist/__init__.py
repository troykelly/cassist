"""Home Assistant config-entry hooks; the standalone client needs no Core."""

from __future__ import annotations

import asyncio
import logging
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from collections.abc import Coroutine

    from homeassistant.config_entries import ConfigEntry
    from homeassistant.core import HomeAssistant


def _entry_module():
    """Load the Core-only module off the event loop."""
    from . import _entry

    return _entry

_LOGGER = logging.getLogger(__name__)


async def finish(hass: HomeAssistant, work: Coroutine[None, None, None], name: str) -> bool:
    """Do work that must not stop half way; return whether a cancel came.

    Core cancels what it does for a browser that goes away. The caller passes
    that on once the work is done. If the work fails as well, the cancel goes
    first, as it would without this function; the error is logged by its type.
    """
    task = hass.async_create_task(work, name)
    cancelled = False
    while not task.done():
        try:
            await asyncio.wait([task])
        except asyncio.CancelledError:
            cancelled = True
    if cancelled and not task.cancelled() and (error := task.exception()) is not None:
        _LOGGER.error("Unexpected %s in %s", type(error).__name__, name)
        raise asyncio.CancelledError from None
    task.result()
    return cancelled


def _have_core_save(hass: HomeAssistant, entry: ConfigEntry) -> None:
    """Make Core save a new entry now, once in its life.

    Core plans to save a new entry only after its setup. If the browser goes
    away during that time, Core cancels the setup and never saves the entry:
    it works until the next restart and is then gone. A shield in here cannot
    prevent that, because the cancelled part is Core's own. Any change to the
    entry does plan a save. This one is the note that it has been made.
    Call it before the first await, where nothing can be cancelled.
    """
    # With the note in place this changes nothing, and Core writes nothing.
    hass.config_entries.async_update_entry(entry, options={**entry.options, "saved": True})


def _player_module():
    """Load the local player off the event loop, only for entries that use it."""
    from . import runtime

    return runtime


async def async_setup_entry(hass: HomeAssistant, entry: ConfigEntry) -> bool | None:
    """Verify a caller-supplied credential once before loading the entry."""
    if entry.data:
        _have_core_save(hass, entry)
        player = await hass.async_add_import_executor_job(_player_module)
        return await player.async_setup_player(hass, entry)
    lifecycle = await hass.async_add_import_executor_job(_entry_module)
    await lifecycle.async_verify_entry(hass, entry)
    return lifecycle.ENTRY_SUCCESS


async def async_unload_entry(hass: HomeAssistant, entry: ConfigEntry) -> bool | None:
    """Let Core retire the loaded snapshot after successful unload."""
    if entry.data:
        return await _player_module().async_unload_player(hass, entry)
    # Core owns and deletes runtime_data after successful unload. There are
    # no subscriptions, sockets, or persistent credentials to retire here.
    # Successful setup has already imported this module; do not add an
    # executor await (and cancellation point) to the unload callback.
    return _entry_module().ENTRY_SUCCESS


async def async_remove_entry(hass: HomeAssistant, entry: ConfigEntry) -> None:
    """Delete the credential of a removed player.

    Core plans to save the removal only after this. If a cancel came through
    here, the entry would be back after a restart, without its credential. So
    pass the cancel on in a way that reaches Core at its next real wait.
    """
    if not entry.data:
        return

    async def remove() -> None:
        try:
            player = await hass.async_add_import_executor_job(_player_module)
            await player.async_remove_player(hass, entry)
        except Exception as error:  # noqa: BLE001
            # Core would only log it. Together with a cancel it would end the
            # removal right here, before Core has planned its save.
            _LOGGER.error("Unexpected %s while removing the player", type(error).__name__)

    if await finish(hass, remove(), "cassist remove player") and (task := asyncio.current_task()):
        task.uncancel()
        task.cancel()
