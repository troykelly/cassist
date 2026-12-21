"""Home Assistant config-entry hooks; the standalone client needs no Core."""

from __future__ import annotations

from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from homeassistant.config_entries import ConfigEntry
    from homeassistant.core import HomeAssistant


def _entry_verifier():
    """Load the Core-only module off the event loop."""
    from ._entry import async_verify_entry

    return async_verify_entry


async def async_setup_entry(hass: HomeAssistant, entry: ConfigEntry) -> bool:
    """Verify a caller-supplied credential once before loading the entry."""
    verify = await hass.async_add_import_executor_job(_entry_verifier)
    await verify(hass, entry)
    return True


async def async_unload_entry(hass: HomeAssistant, entry: ConfigEntry) -> bool:
    """Let Core retire the loaded snapshot after successful unload."""
    # Core owns and deletes runtime_data after successful unload. There are
    # no subscriptions, sockets, or persistent credentials to retire here.
    return True
