"""Repairs: each one exists exactly while its text is true."""

from __future__ import annotations

import json
import logging
from collections.abc import Callable, Coroutine
from datetime import datetime
from typing import TYPE_CHECKING, Any

from homeassistant.core import CALLBACK_TYPE, HassJob, HomeAssistant, callback
from homeassistant.helpers import issue_registry as ir
from homeassistant.helpers.event import async_call_later
from homeassistant.helpers.storage import STORAGE_DIR

from ._words import moment
from .const import CONF_PAIRING, DOMAIN, GUIDE
from .storage import PairingFile, StorageFailed

if TYPE_CHECKING:
    from homeassistant.config_entries import ConfigEntry

_LOGGER = logging.getLogger(__name__)

NOT_CONFIRMED = "not_confirmed"
UPDATE_NEEDED = "update_needed"
NO_CONNECTION = "no_connection"
# Core saves entries and repairs with a delay of seconds. Until then the
# pairing file stays the only mark that survives a crash.
SAVED_SECONDS = 60
_LEFTOVERS = "cassist.leftovers"
_RECOVERY = "cassist.recovery"
_ORPHANED = "orphaned_"
REMOVED_SECONDS = 5  # Core's file names a removed entry for about a second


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
    if (used := used_handles(hass)) is None:
        return
    await PairingFile.get(hass).tidy(used)
    await clear_deleted(hass)


async def clear_deleted(hass: HomeAssistant) -> None:
    """Take back what set_not_deleted() said about tokens that are gone now."""
    pairings = PairingFile.get(hass)
    for issue in list(ir.async_get(hass).issues.values()):
        handle = (issue.data or {}).get("pairing")
        if issue.domain == DOMAIN and isinstance(handle, str) and not await pairings.has(handle):
            ir.async_delete_issue(hass, DOMAIN, issue.issue_id)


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
def set_not_deleted(
    hass: HomeAssistant, entry: ConfigEntry, present: bool, *, paired: int | None = None,
) -> None:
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
        data={"kind": "done", "pairing": entry.data[CONF_PAIRING]},  # a handle, not the token
        is_fixable=True,
        is_persistent=True,
        severity=ir.IssueSeverity.WARNING,
        translation_key="pairing_not_deleted",
        translation_placeholders={**moment(paired), "name": entry.title, "guide": GUIDE},
    )


def _pending(hass: HomeAssistant) -> dict[str, CALLBACK_TYPE]:
    return hass.data.setdefault(_LEFTOVERS, {})


@callback
def leftover(
    hass: HomeAssistant, attempt: str, name: str | None, begun: int | None = None,
) -> None:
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
        # Fixed here and not when somebody opens it: Core shows it also without Cassist. For the
        # same reason no address is named: later, another device can answer there.
        translation_placeholders={**moment(begun), "guide": GUIDE, **({} if name is None else {"name": name})},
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
        if issue is None or await hass.async_add_executor_job(_is_saved, hass, f"leftover_{attempt}"):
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


async def recover(hass: HomeAssistant) -> None:
    """Make way for a new pairing file if the old one cannot be used.

    The storage does the work and says what is left: whom to tell, and when
    another call is useful. Whatever goes wrong is a StorageFailed, which the
    callers pass over: this must never stop a pairing or a setup. If the file
    really cannot be used, their own next step fails before anything is sent.
    """
    try:
        recovery = await PairingFile.get(hass).recover()
    except StorageFailed:
        raise
    except Exception as error:  # noqa: BLE001 - only the type may be shown
        _LOGGER.error("Unexpected %s while looking after the saved pairings", type(error).__name__)
        raise StorageFailed from None
    for name in recovery.untold:
        issue_id = f"unreadable_{name}"
        if issue_id in hass.data.get(_RECOVERY, {}):
            continue  # raised a moment ago; it may be done already
        if ir.async_get(hass).async_get_issue(DOMAIN, issue_id) is None:
            _drop_not_deleted(hass)
        ir.async_create_issue(
            hass, DOMAIN, issue_id,
            data={"kind": "unreadable", "file": name},
            is_fixable=True,
            is_persistent=True,
            severity=ir.IssueSeverity.WARNING,
            translation_key="pairings_unreadable",
            translation_placeholders={"file": name, "guide": GUIDE},
        )
        _later(hass, issue_id, SAVED_SECONDS, _tell, issue_id, name)
    if recovery.again_in is not None:
        recover_later(hass, recovery.again_in)
    for note in recovery.orphaned:
        _say_orphaned(hass, note)
    # "A key may be left" may not be true any more. This reads the file only if
    # there is such a repair.
    await clear_deleted(hass)


@callback
def _say_orphaned(hass: HomeAssistant, note: str) -> None:
    """Say that keys without a player were deleted, but maybe not their pairings.

    Core calls nothing of ours if it removes a player while our files are
    missing. The storage has deleted such keys and keeps the note until told().
    """
    issue_id = f"{_ORPHANED}{note}"
    if issue_id in hass.data.get(_RECOVERY, {}):
        return  # raised a moment ago; it may be done already
    registry = ir.async_get(hass)
    for domain, older in list(registry.issues):
        # An older one says the same. The new one needs an identifier of its
        # own, or it would stay hidden if the owner has ignored the older one.
        if domain == DOMAIN and older.startswith(_ORPHANED) and older != issue_id:
            ir.async_delete_issue(hass, DOMAIN, older)
    ir.async_create_issue(
        hass, DOMAIN, issue_id,
        data={"kind": "orphaned", "note": note},
        is_fixable=True,
        is_persistent=True,
        severity=ir.IssueSeverity.WARNING,
        translation_key="pairing_orphaned",
        translation_placeholders={"guide": GUIDE},
    )
    _later(hass, issue_id, SAVED_SECONDS, _tell, issue_id, note)


@callback
def _drop_not_deleted(hass: HomeAssistant) -> None:
    """Whatever token could not be deleted was in the file set aside just now.

    The new repair covers every pairing in it, so one message is enough.
    """
    for domain, issue_id in list(ir.async_get(hass).issues):
        if domain == DOMAIN and issue_id.startswith("not_deleted_"):
            ir.async_delete_issue(hass, DOMAIN, issue_id)


async def finish_noted(hass: HomeAssistant, issue_id: str, name: str) -> None:
    """The owner has dealt with it; remember that at once, not in a minute."""
    if cancel := hass.data.get(_RECOVERY, {}).pop(issue_id, None):
        cancel()
    try:
        await PairingFile.get(hass).told(name)
    except StorageFailed:
        pass  # the repair can come back; that is the safe side


async def _tell(hass: HomeAssistant, issue_id: str, name: str) -> None:
    """The note in the storage may go once the repair is saved, or is done."""
    if ir.async_get(hass).async_get_issue(DOMAIN, issue_id) is None or (
        await hass.async_add_executor_job(_is_saved, hass, issue_id)
    ):
        await PairingFile.get(hass).told(name)


@callback
def recover_later(hass: HomeAssistant, delay: float) -> None:
    """Call recover() once more; a new time replaces the old one."""
    _later(hass, "recover", delay, recover)


@callback
def _later(
    hass: HomeAssistant, name: str, delay: float,
    action: Callable[..., Coroutine[Any, Any, None]], *arguments: str,
) -> None:
    timers: dict[str, CALLBACK_TYPE] = hass.data.setdefault(_RECOVERY, {})
    if cancel := timers.pop(name, None):
        cancel()

    async def run(_now: datetime) -> None:
        timers.pop(name, None)
        try:
            await action(hass, *arguments)
        except StorageFailed:
            _LOGGER.warning("Could not look after the saved pairings of Cassist")

    timers[name] = async_call_later(
        hass, delay, HassJob(run, f"cassist {name}", cancel_on_shutdown=True),
    )


def _is_saved(hass: HomeAssistant, issue_id: str) -> bool:
    """Look for the repair in Core's own file; runs in the executor."""
    try:
        with open(hass.config.path(STORAGE_DIR, ir.STORAGE_KEY), encoding="utf-8") as file:
            saved = json.load(file)["data"]["issues"]
        return any(
            issue["domain"] == DOMAIN and issue["issue_id"] == issue_id and issue["is_persistent"]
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
            leftover(hass, left.attempt, left.name, left.begun)
