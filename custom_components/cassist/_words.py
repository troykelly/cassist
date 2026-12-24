"""What the texts about pairing say of a place and a time.

Where Home Assistant does not know one of them, the words say so. Nothing is guessed:
somebody could otherwise remove the pairing that works.
"""

from __future__ import annotations

from typing import TYPE_CHECKING

from homeassistant.core import HomeAssistant, callback
from homeassistant.helpers import device_registry as dr
from homeassistant.util import dt as dt_util

from .const import DOMAIN

if TYPE_CHECKING:
    from homeassistant.config_entries import ConfigEntry

ADD, PAIRED = "add-home-assistant", "paired-devices"  # places on the web page of Cassist
_PAGE = "Cassist's web page"
_CHECKED = "cassist_checked"  # in hass.data: by lasting key and address, whether that key was there last


@callback
def engine_device(hass: HomeAssistant, entry: ConfigEntry) -> dr.DeviceEntry | None:
    """The device of Cassist itself, not one of its rooms."""
    return next((
        device for device in dr.async_entries_for_config_entry(dr.async_get(hass), entry.entry_id)
        if (DOMAIN, entry.unique_id) in device.identifiers), None)


@callback
def note_check(hass: HomeAssistant, entry: ConfigEntry | None, pin: str, address: str, ours: bool | None) -> None:
    """Remember for this session who answered at an address, and let the link of the device follow.

    None: the key was right, but the certificate is not valid now. That is no proof, and no stranger.
    """
    hass.data.setdefault(_CHECKED, {})[pin, address] = ours
    if entry is None or entry.unique_id != pin or (device := engine_device(hass, entry)) is None:
        return
    if ours or device.configuration_url == address:
        dr.async_get(hass).async_update_device(device.id, configuration_url=address if ours else None)


@callback
def is_ours(hass: HomeAssistant, pin: str, address: str) -> bool | None:
    """Whether the key was right there when it was checked last; None if not in this session.

    This alone decides whether a text or a link may lead somebody there: a router can give the
    address to another device. Ask it when something is shown, and never keep the answer.
    """
    return hass.data.get(_CHECKED, {}).get((pin, address))


@callback
def place(hass: HomeAssistant, pin: str, address: str, where: str) -> dict[str, str]:
    """The link to a place on the web page, and the address that must be there, if it is proven."""
    if not is_ours(hass, pin, address):
        return {"page": _PAGE, "address": "the one that Cassist showed after the installation"}
    return {"page": f"[{_PAGE}]({address}/#{where})", "address": address}


def moment(seconds: int | None) -> dict[str, str]:
    """When a pairing was made, as the list on the web page can show it too."""
    if seconds is None:
        return {"when": "at a time that Home Assistant does not know"}
    local = dt_util.as_local(dt_util.utc_from_timestamp(seconds))
    return {"when": f"on {local.day} {local:%B %Y at %H:%M}"}
