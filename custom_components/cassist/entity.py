"""Who is calling."""

from __future__ import annotations

import time

from homeassistant.core import Context, HomeAssistant
from homeassistant.util.ulid import ulid_to_bytes_or_none

from .const import PERSON_SECONDS


async def is_person(hass: HomeAssistant, context: Context | None) -> bool:
    """Return whether a person clearly made this call just now.

    Anything unclear is not a person. A program that uses a person's access
    token looks like that person; Core does not say how a call came in.
    """
    if context is None or context.user_id is None or context.parent_id is not None:
        return False
    if (raw := ulid_to_bytes_or_none(context.id)) is None:
        return False
    # The first 48 bits of a ULID are its time in milliseconds.
    age = time.time() - int.from_bytes(raw[:6]) / 1000
    if not -0.001 <= age <= PERSON_SECONDS:
        return False
    user = await hass.auth.async_get_user(context.user_id)
    return user is not None and user.is_active and not user.system_generated
