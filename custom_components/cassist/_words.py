"""What the texts about pairing say of a place and a time.

Where Home Assistant does not know one of them, the words say so. Nothing is guessed:
somebody could otherwise remove the pairing that works.
"""

from __future__ import annotations

from homeassistant.core import HomeAssistant, callback
from homeassistant.util import dt as dt_util

ADD, PAIRED = "add-home-assistant", "paired-devices"  # places on the web page of Cassist
_PAGE = "Cassist's web page"
_CHECKED = "cassist_checked"  # in hass.data: by the lasting key, the last address and whether it had that key


@callback
def note_check(hass: HomeAssistant, pin: str, address: str, ours: bool) -> None:
    """Remember for this session who answered at an address of a paired Cassist."""
    hass.data.setdefault(_CHECKED, {})[pin] = address, ours


@callback
def is_ours(hass: HomeAssistant, pin: str, address: str) -> bool | None:
    """Whether the key was right there when it was checked last; None if not in this session.

    Only then may a text lead somebody there: a router can give the address to another device.
    """
    checked, ours = hass.data.get(_CHECKED, {}).get(pin, (None, None))
    return ours if checked == address else None


def place(address: str | None, where: str) -> dict[str, str]:
    """The link to a place on the web page, and the address that must be there."""
    if not address:
        return {"page": _PAGE, "address": "the one that Cassist showed after the installation"}
    return {"page": f"[{_PAGE}]({address}/#{where})", "address": address}


def moment(seconds: int | None) -> dict[str, str]:
    """When a pairing was made, as the list on the web page can show it too."""
    if seconds is None:
        return {"when": "at a time that Home Assistant does not know"}
    local = dt_util.as_local(dt_util.utc_from_timestamp(seconds))
    return {"when": f"on {local.day} {local:%B %Y at %H:%M}"}
