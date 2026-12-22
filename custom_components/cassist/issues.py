"""Repairs: each one exists exactly while its text is true."""

from __future__ import annotations

import json
import logging
from datetime import datetime
from typing import TYPE_CHECKING

from homeassistant.core import CALLBACK_TYPE, HassJob, HomeAssistant, callback
from homeassistant.helpers import issue_registry as ir
from homeassistant.helpers.event import async_call_later
from homeassistant.helpers.storage import STORAGE_DIR

from .const import COMMANDS, CONF_PAIRING, DOMAIN
from .storage import PairingFile, StorageFailed

if TYPE_CHECKING:
    from homeassistant.config_entries import ConfigEntry

_LOGGER = logging.getLogger(__name__)

APPROVAL_ENDING = "approval_ending"
NOT_CONFIRMED = "not_confirmed"
UPDATE_NEEDED = "update_needed"
NO_CONNECTION = "no_connection"
# Core saves entries and repairs with a delay of seconds. Until then the
# pairing file stays the only mark that survives a crash.
SAVED_SECONDS = 60
_LEFTOVERS = "cassist.leftovers"


def used_handles(hass: HomeAssistant) -> set[str] | None:
    """Return the pairings that any entry uses, or None if one is unclear.

    Core's list has every entry, also a disabled, failed or unloaded one.
    Never keep the result: a flow can add an entry at any time.
    """
    used = set()
    for entry in hass.config_entries.async_entries(DOMAIN):
        if not entry.data:
            continue  # the older kind, which has no saved pairing
        handle = entry.data.get(CONF_PAIRING)
        if not isinstance(handle, str) or not handle:
            return None
        used.add(handle)
    return used


async def tidy(hass: HomeAssistant) -> None:
    """Delete what no entry uses, but nothing if that is unclear."""
    if (used := used_handles(hass)) is not None:
        await PairingFile.get(hass).tidy(used)


@callback
def set_entry_issue(hass: HomeAssistant, entry: ConfigEntry, kind: str, present: bool) -> None:
    """Create or remove one of the repairs of an entry."""
    issue_id = f"{kind}_{entry.entry_id}"
    if not present:
        ir.async_delete_issue(hass, DOMAIN, issue_id)
        return
    ir.async_create_issue(
        hass, DOMAIN, issue_id,
        data={"kind": kind, "entry_id": entry.entry_id},
        is_fixable=kind not in (UPDATE_NEEDED, NO_CONNECTION),
        severity=ir.IssueSeverity.WARNING,
        translation_key=kind,
        translation_placeholders={"name": entry.title},
    )


@callback
def set_not_deleted(hass: HomeAssistant, entry: ConfigEntry, present: bool) -> None:
    """Say that the token of a removed entry may still be in the file.

    Removing the pairing on the player makes it useless. Persistent, because
    after a restart nothing of Cassist may be loaded; Core's plain confirm step
    is enough for "Done".
    """
    issue_id = f"not_deleted_{entry.entry_id}"
    if not present:
        ir.async_delete_issue(hass, DOMAIN, issue_id)
        return
    _LOGGER.warning("Could not delete the saved pairing of %s", entry.title)
    ir.async_create_issue(
        hass, DOMAIN, issue_id,
        data={"kind": "done"},
        is_fixable=True,
        is_persistent=True,
        severity=ir.IssueSeverity.WARNING,
        translation_key="pairing_not_deleted",
        translation_placeholders={**COMMANDS, "name": entry.title},
    )


def _pending(hass: HomeAssistant) -> dict[str, CALLBACK_TYPE]:
    return hass.data.setdefault(_LEFTOVERS, {})


@callback
def leftover(hass: HomeAssistant, attempt: str, name: str | None) -> None:
    """Say that an unfinished pairing may be left on the player.

    Persistent, so that it outlives a restart. If Cassist is not loaded then,
    Core shows it with a plain confirm step and tells nobody about "Done". So
    once the repair is saved, it is the only mark, and the attempt ends.
    """
    kind = "pairing_uncertain" if name is None else "pairing_uncertain_again"
    ir.async_create_issue(
        hass, DOMAIN, f"leftover_{attempt}",
        data={"kind": "leftover", "attempt": attempt},
        is_fixable=True,
        is_persistent=True,
        severity=ir.IssueSeverity.WARNING,
        translation_key=kind,
        translation_placeholders=COMMANDS if name is None else {**COMMANDS, "name": name},
    )
    pending = _pending(hass)
    if attempt in pending:
        return

    async def saved(_now: datetime) -> None:
        pending.pop(attempt, None)
        # Gone already: the owner selected "Done" in Core's own step. Otherwise
        # look, because Core only logs a failed write. Without proof the mark
        # stays, and the next setup or flow raises the repair again.
        issue = ir.async_get(hass).async_get_issue(DOMAIN, f"leftover_{attempt}")
        if issue is None or await hass.async_add_executor_job(_is_saved, hass, attempt):
            await _forget(hass, attempt)

    pending[attempt] = async_call_later(
        hass, SAVED_SECONDS, HassJob(saved, "cassist leftover saved", cancel_on_shutdown=True),
    )


@callback
def clear_leftover(hass: HomeAssistant, attempt: str) -> None:
    """Remove the repair of an attempt that is settled."""
    if cancel := _pending(hass).pop(attempt, None):
        cancel()
    ir.async_delete_issue(hass, DOMAIN, f"leftover_{attempt}")


async def finish_leftover(hass: HomeAssistant, attempt: str) -> None:
    """The owner has dealt with it."""
    clear_leftover(hass, attempt)
    await _forget(hass, attempt)


def _is_saved(hass: HomeAssistant, attempt: str) -> bool:
    """Look for the repair in Core's own file; runs in the executor."""
    try:
        with open(hass.config.path(STORAGE_DIR, ir.STORAGE_KEY), encoding="utf-8") as file:
            saved = json.load(file)["data"]["issues"]
        return any(
            issue["domain"] == DOMAIN and issue["issue_id"] == f"leftover_{attempt}" and issue["is_persistent"]
            for issue in saved
        )
    except (OSError, ValueError, KeyError, TypeError):
        return False


async def _forget(hass: HomeAssistant, attempt: str) -> None:
    try:
        await PairingFile.get(hass).end_attempt(attempt)
    except StorageFailed:
        # The mark stays, so the repair can come back. That is the safe side.
        pass


async def raise_leftovers(hass: HomeAssistant) -> None:
    """Raise a repair for each attempt that no entry and no open flow uses."""
    if (used := used_handles(hass)) is None:
        return
    for left in await PairingFile.get(hass).leftovers(used):
        # One raised a moment ago may be done already; do not bring it back.
        if left.attempt not in _pending(hass):
            leftover(hass, left.attempt, left.name)
