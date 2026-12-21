"""Home Assistant config-entry hooks; the standalone client needs no Core."""

from __future__ import annotations

from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from homeassistant.config_entries import ConfigEntry
    from homeassistant.core import HomeAssistant


def _entry_module():
    """Load the Core-only module off the event loop."""
    from . import _entry

    return _entry


async def async_setup_entry(hass: HomeAssistant, entry: ConfigEntry) -> bool | None:
    """Verify a caller-supplied credential once before loading the entry."""
    lifecycle = await hass.async_add_import_executor_job(_entry_module)
    await lifecycle.async_verify_entry(hass, entry)
    return lifecycle.ENTRY_SUCCESS


async def async_unload_entry(hass: HomeAssistant, entry: ConfigEntry) -> bool | None:
    """Let Core retire the loaded snapshot after successful unload."""
    # Core owns and deletes runtime_data after successful unload. There are
    # no subscriptions, sockets, or persistent credentials to retire here.
    # Successful setup has already imported this module; do not add an
    # executor await (and cancellation point) to the unload callback.
    return _entry_module().ENTRY_SUCCESS
