"""Entry-scoped, volatile authority for one explicit Core setup operation."""

from __future__ import annotations

import asyncio
from collections.abc import Iterator
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from typing import TYPE_CHECKING

from homeassistant.const import MAJOR_VERSION, MINOR_VERSION
from homeassistant.exceptions import ConfigEntryAuthFailed, ConfigEntryError

from . import client

if TYPE_CHECKING:
    from homeassistant.config_entries import ConfigEntry
    from homeassistant.core import HomeAssistant

DOMAIN = "cassist"
APPROVAL_REQUIRED = "Cassist setup was not explicitly approved"
AUTH_REQUIRED = "Fresh Cassist approval is required"
VERIFICATION_FAILED = "Cassist verification failed"
# Core 2026.10 requires boolean success; 2026.11 switches entry hooks to
# None for success and exceptions for failure. Use each native contract.
ENTRY_SUCCESS = True if (MAJOR_VERSION, MINOR_VERSION) < (2026, 11) else None


@dataclass(slots=True, repr=False)
class _Approval:
    binding: tuple[HomeAssistant, ConfigEntry, asyncio.Task, str, client.CredentialStore] | None


_APPROVAL: ContextVar[_Approval | None] = ContextVar("cassist_entry_approval", default=None)


@contextmanager
def explicit_entry_verification(
    hass: HomeAssistant, entry: ConfigEntry, handle: str, store: client.CredentialStore,
) -> Iterator[None]:
    """Bracket an explicit awaited Core setup using an already approved binding.

    The caller supplies protected volatile storage. This neither issues nor
    redeems a grant. Keep entry data/options empty and do not persist the
    handle. Setup must be directly awaited on the same task; component
    bootstrap and child tasks are not approval paths. A task that inherited a
    spent approval may open its own; one that inherited a live approval may not.
    """
    inherited = _APPROVAL.get()
    if (
        entry.domain != DOMAIN or type(handle) is not str or not 1 <= len(handle) <= 256
        or (inherited is not None and inherited.binding is not None)
    ):
        raise ValueError("Invalid Cassist verification scope")
    owner = asyncio.current_task()
    if owner is None:
        raise ValueError("Invalid Cassist verification task")
    approval = _Approval((hass, entry, owner, handle, store))
    del hass, entry, owner, handle, store
    token = _APPROVAL.set(approval)
    try:
        yield
    finally:
        approval.binding = None
        _APPROVAL.reset(token)


async def async_verify_entry(hass: HomeAssistant, entry: ConfigEntry) -> None:
    """One shot; successful Core runtime owns only the sanitized snapshot."""
    if entry.data or entry.options:
        raise ConfigEntryError(VERIFICATION_FAILED)
    approval = _APPROVAL.get()
    if approval is None or approval.binding is None:
        raise ConfigEntryError(APPROVAL_REQUIRED)
    authorized_hass, authorized_entry, owner, handle, store = approval.binding
    if authorized_hass is not hass or authorized_entry is not entry or owner is not asyncio.current_task():
        del handle, store
        raise ConfigEntryError(APPROVAL_REQUIRED)
    approval.binding = None
    del authorized_hass, authorized_entry, owner
    error = None
    try:
        snapshot = await client.verify_capabilities(handle, store)
    except client.ReauthenticationRequired:
        error = ConfigEntryAuthFailed(AUTH_REQUIRED)
    except (client.ClientError, client.IdentityMismatch):
        # NotReady would schedule reconnects. Do not attach the backend
        # exception to anything Core can log, even in debug mode.
        error = ConfigEntryError(VERIFICATION_FAILED)
    finally:
        del handle, store
    if error is not None:
        raise error
    entry.runtime_data = snapshot
