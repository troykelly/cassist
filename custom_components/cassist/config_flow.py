"""Pair with a player: add it, or pair it again.

The code is a secret and works once. It is never kept in the flow, returned to
the form or sent a second time. From the moment it may have been sent, every
end without success leaves a repair, because the player may have a pairing
that nobody uses.
"""

from __future__ import annotations

import asyncio
import logging
from collections.abc import Mapping
from contextlib import suppress
from datetime import datetime
from ipaddress import ip_network
from typing import Any
from unicodedata import category

import probatio
from homeassistant.config_entries import (
    SOURCE_IGNORE,
    SOURCE_RECONFIGURE,
    SOURCE_USER,
    SOURCE_ZEROCONF,
    ConfigEntry,
    ConfigEntryState,
    ConfigFlow,
    ConfigFlowResult,
    UnknownEntry,
)
from homeassistant.core import CALLBACK_TYPE, HassJob, callback
from homeassistant.data_entry_flow import UnknownFlow
from homeassistant.helpers.event import async_call_later
from homeassistant.helpers.selector import (
    TextSelector,
    TextSelectorConfig,
    TextSelectorType,
)
from homeassistant.helpers.service_info.zeroconf import ZeroconfServiceInfo

from . import client, issues
from ._local_transport import IdentityMismatch
from ._player_link import open_link
from ._player_types import NotNegotiated, RequestFailed, Snapshot
from .const import (
    COMMANDS,
    CONF_PAIRING,
    DOMAIN,
    EXAMPLE_ADDRESS,
    TITLE,
    WATCH_RETRY_CODES,
)
from .handoff import Handoff, InvalidAddress, read_address, read_code
from .runtime import PlayerRuntime
from .storage import CodeUsed, PairingFile, StorageFailed

_LOGGER = logging.getLogger(__name__)

_ADDRESS = "address"
_CODE = "code"
_SCHEMA = probatio.Schema({
    probatio.Required(_ADDRESS): TextSelector(TextSelectorConfig(autocomplete="off")),
    probatio.Required(_CODE): TextSelector(
        TextSelectorConfig(type=TextSelectorType.PASSWORD, autocomplete="one-time-code")
    ),
})
# An invalid address is shown again only if it is too short to be a code that
# was pasted into the wrong field.
_ECHO_LIMIT = 64
# A browser that disappears tells nobody. After this the flow ends by itself,
# so that its repair appears.
_ABANDONED_SECONDS = 1800
_NEW_ENTRY = {SOURCE_USER, SOURCE_ZEROCONF}
_SERVICE = "_cassist._tcp.local."
_HOME_NETWORKS = tuple(
    ip_network(cidr) for cidr in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "fc00::/7")
)
_DISCOVERY_RESERVATION = "cassist_pairing_pin"


def _discovery_claim(info: ZeroconfServiceInfo) -> str | None:
    if info.type != _SERVICE or not info.port or not 1 <= info.port <= 65535:
        return None
    if not any(address in network for address in info.ip_addresses for network in _HOME_NETWORKS):
        return None
    txt = {key.lower(): value for key, value in info.properties.items()}
    versions = txt.get("protovers")
    if txt.get("txtvers") != "1" or not isinstance(versions, str) or "1" not in versions.split(","):
        return None
    claim = txt.get("id")
    if not isinstance(claim, str):
        return None
    try:
        client._b64(claim, 32)
    except ValueError:
        return None
    return claim


class _NoEvents:
    """The check needs one snapshot and nothing after it."""

    def snapshot(self, snapshot: Snapshot) -> None:
        pass

    def watch_ended(self, code: str) -> None:
        pass

    def lost(self) -> None:
        pass


class CassistConfigFlow(ConfigFlow, domain=DOMAIN):
    """One window, from the form to a tested pairing."""

    VERSION = 1

    def __init__(self) -> None:
        self._form = "user"  # the step with the two fields
        self._address: str | None = None
        self._errors: dict[str, str] = {}
        self._submitting = asyncio.Lock()
        self._task: asyncio.Task[str] | None = None
        self._attempt: str | None = None  # set while the code may have been sent
        self._handle: str | None = None  # the new token
        self._failure = "pairing_uncertain"
        self._finishing = False
        self._removed = False
        self._cancel_abandoned: CALLBACK_TYPE | None = None
        self._claim: str | None = None
        self._touched_pairing = False

    # Forms

    async def async_step_zeroconf(self, discovery_info: ZeroconfServiceInfo) -> ConfigFlowResult:
        # Never attach untrusted discovery keys to paired entries, even on abort.
        self.context.pop("discovery_key", None)
        if (claim := _discovery_claim(discovery_info)) is None:
            return self.async_abort(reason="invalid_discovery")
        if existing := self._configured(claim):
            return self._already_configured(existing)
        passive_id = f"discovery:{claim}"
        if existing := self._configured(passive_id):
            return self._already_configured(existing)
        if self._peers(passive_id) or self._peers(claim):
            return self.async_abort(reason="already_in_progress")
        await self.async_set_unique_id(passive_id, raise_on_progress=False)
        self._claim = claim
        name = discovery_info.name.removesuffix(f".{_SERVICE}")[:63]
        plain = "".join(ch for ch in name if not category(ch).startswith("C") and ch not in "<>&").strip()
        # Core uses the same flow_title for reauthentication; do not label a
        # previously paired player's reauthentication notice as unverified.
        self.context["title_placeholders"] = {"name": f"{plain or TITLE} · Unverified"}
        self._address = ""
        return await self.async_step_discovery_pair()

    async def async_step_discovery_pair(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        return await self._async_fields("discovery_pair", user_input)

    async def async_step_discovery_mismatch(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        return await self.async_step_discovery_pair(user_input)

    async def async_step_ignore(self, user_input: dict[str, Any]) -> ConfigFlowResult:
        # Core copies the ID from a discovery window. A stale Ignore action
        # must never create an ignored entry under a real pairing ID.
        if not str(user_input.get("unique_id", "")).startswith("discovery:"):
            return self.async_abort(reason="invalid_discovery")
        return await super().async_step_ignore(user_input)

    async def async_step_user(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        return await self._async_fields("user", user_input)

    async def async_step_reconfigure(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        return await self._async_fields("reconfigure", user_input)

    async def async_step_reauth(self, entry_data: Mapping[str, Any]) -> ConfigFlowResult:
        """Core starts here. The engine does not say why a pairing no longer works."""
        return await self._async_fields("reauth_removed", None)

    async def async_step_reauth_removed(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        return await self._async_fields("reauth_removed", user_input)

    async def _async_fields(self, step: str, user_input: dict[str, Any] | None) -> ConfigFlowResult:
        self._form = step
        if user_input is not None:
            async with self._submitting:
                self._raise_if_over()
                if self._task is None:
                    return await self._async_submit(user_input)
                # The same form was sent twice; the first one counts.
                return await self.async_step_pairing()
        if self._address is None:
            await self._async_recover()
            with suppress(StorageFailed):
                await issues.raise_leftovers(self.hass)
            pairing = await self._async_saved()
            self._address = "" if pairing is None else pairing.address
        return self._show_fields()

    def _show_fields(self) -> ConfigFlowResult:
        errors, self._errors = self._errors, {}
        step_id = self._form
        if step_id == "discovery_pair" and errors.get(_CODE) == "discovery_mismatch":
            step_id = "discovery_mismatch"
        return self.async_show_form(
            step_id=step_id,
            data_schema=self.add_suggested_values_to_schema(
                _SCHEMA, {_ADDRESS: self._address} if self._address else None
            ),
            errors=errors,
            description_placeholders=self._placeholders(example_address=EXAMPLE_ADDRESS),
        )

    async def _async_submit(self, user_input: dict[str, Any]) -> ConfigFlowResult:
        """Check everything that can be checked before anything is sent."""
        typed = user_input[_ADDRESS]
        self._address = typed if len(typed) <= _ECHO_LIMIT else ""
        origin = handoff = None
        try:
            origin = read_address(typed)
            self._address = f"https://{origin.authority}"
        except InvalidAddress:
            self._errors[_ADDRESS] = "invalid_address"
        try:
            handoff = read_code(user_input[_CODE])
        except client.InvalidHandoff:
            self._errors[_CODE] = "invalid_code"
        if origin is None or handoff is None:
            return self._show_fields()
        if origin != handoff.origin:
            self._errors[_ADDRESS] = "address_mismatch"
            return self._show_fields()
        if self.source == SOURCE_ZEROCONF and handoff.pin != self._claim:
            self._errors[_CODE] = "discovery_mismatch"
            return self._show_fields()

        entry = self._entry()
        if self.source in _NEW_ENTRY:
            if existing := self._configured(handoff.pin):
                return self._already_configured(existing)
            if (
                self._async_in_progress(
                    include_uninitialized=True, match_context={_DISCOVERY_RESERVATION: handoff.pin}
                )
                or any(
                    SOURCE_ZEROCONF in (self.source, other["context"]["source"])
                    for other in self._peers(handoff.pin)
                )
            ):
                return self.async_abort(reason="already_in_progress")
            # Keep Ignore namespaced until creation. No suspension before the
            # reservation: another submit must see it before any storage or I/O.
            if self.source == SOURCE_ZEROCONF:
                self.context[_DISCOVERY_RESERVATION] = handoff.pin
            else:
                await self.async_set_unique_id(handoff.pin, raise_on_progress=False)
        elif entry is None:
            raise UnknownEntry
        elif entry.unique_id != handoff.pin:
            self._errors[_CODE] = "other_player"
            return self._show_fields()

        # A failure to save raises here: nothing is sent, and Core shows its
        # own error.
        self._touched_pairing = True
        try:
            await self._async_recover()
            file = PairingFile.get(self.hass)
            attempt = await file.begin_attempt(entry.title if entry else None, handoff.mark)
        except CodeUsed:
            await self._release_reservation()
            self._errors[_CODE] = "code_refused"
            return self._show_fields()
        except (Exception, asyncio.CancelledError):
            await self._release_reservation()
            raise
        if self._removed:
            with suppress(StorageFailed):
                await file.end_attempt(attempt, unsent=True)
            raise UnknownFlow
        # No await from here until Core has the task, so that closing the
        # window always finds the attempt and cancels the task.
        self._attempt = attempt
        self._expect_end()
        self._task = self.hass.async_create_task(
            self._async_pair(handoff), "cassist pairing", eager_start=False
        )
        return await self.async_step_pairing()

    # Pairing

    async def async_step_pairing(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        assert self._task is not None
        if not self._task.done():
            return self.async_show_progress(
                step_id="pairing", progress_action="pairing", progress_task=self._task
            )
        step = self._task.result()
        if step == self._form:
            self._task = None
        return self.async_show_progress_done(next_step_id=step)

    async def _async_pair(self, handoff: Handoff) -> str:
        """Send the code once and return the next step."""
        try:
            self._handle = await client.pair(handoff.envelope, self)
        except client.InvalidHandoff:
            return await self._async_ask_again(_CODE, "invalid_code", unsent=True)
        except client.Unavailable:
            return await self._async_ask_again(_ADDRESS, "cannot_reach", unsent=True)
        except IdentityMismatch:
            return await self._async_ask_again(_ADDRESS, "not_confirmed", unsent=True)
        except client.PairingRejected:
            return await self._async_ask_again(_CODE, "code_refused", unsent=False)
        except client.PairingUncertain:
            return self._fail("pairing_uncertain")
        except Exception as error:  # noqa: BLE001 - the code may have been sent
            _LOGGER.error("Unexpected %s while pairing", type(error).__name__)
            return self._fail("pairing_uncertain")
        return await self._async_check()

    async def save(self, credentials: client.Credentials) -> str:
        """Store the token for client.pair (client.CredentialStore)."""
        return await PairingFile.get(self.hass).save(credentials, attempt=self._attempt)

    async def load(self, handle: str) -> client.Credentials | None:
        return await PairingFile.get(self.hass).load(handle)

    async def _async_ask_again(self, field: str, error: str, *, unsent: bool) -> str:
        """The player has no new pairing, so the attempt is over."""
        attempt, self._attempt = self._attempt, None
        self._expect_end(False)
        self._errors[field] = error
        with suppress(StorageFailed):
            await PairingFile.get(self.hass).end_attempt(attempt, unsent=unsent)
        await self._release_reservation()
        return self._form

    def _fail(self, reason: str) -> str:
        self._failure = reason
        return "failed"

    async def _async_check(self) -> str:
        """Open the player once with the new token, and close it again.

        The entry connects only afterwards: a player counts connections.
        """
        try:
            if (credentials := await self.load(self._handle)) is None:
                return self._fail("pairing_uncertain")
            link = await open_link(credentials, _NoEvents())
            try:
                await link.watch()
            finally:
                await link.close()
            await PairingFile.get(self.hass).set_flags(self._handle, watched=True)
        except client.NoAccessNow:
            return "no_access"
        except client.Unavailable:
            return "connect"
        except RequestFailed as error:
            if error.code == "not_found":
                return self._fail("no_player")
            if error.code in WATCH_RETRY_CODES:
                return "connect"
            return self._fail("update_needed")
        except (NotNegotiated, client.ProtocolFailure):
            return self._fail("update_needed")
        except (client.ReauthenticationRequired, IdentityMismatch, StorageFailed):
            return self._fail("pairing_uncertain")
        except Exception as error:  # noqa: BLE001 - the player has a pairing
            _LOGGER.error("Unexpected %s while opening the player", type(error).__name__)
            return self._fail("pairing_uncertain")
        return "finish"

    async def async_step_connect(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        """Paired, but the player did not open. The code is not needed again."""
        return await self._async_try_again("connect", "still_closed", user_input)

    async def async_step_no_access(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        """Paired, and Cassist answers, but it gives this device no access for now."""
        return await self._async_try_again("no_access", "still_no_access", user_input)

    async def _async_try_again(self, here: str, still: str, user_input: dict[str, Any] | None) -> ConfigFlowResult:
        errors = {}
        if user_input is not None:
            async with self._submitting:
                self._raise_if_over()
                self._expect_end()
                step = await self._async_check()
            self._raise_if_over()
            if step != here:
                return await getattr(self, f"async_step_{step}")()
            errors["base"] = still
        return self.async_show_form(step_id=here, data_schema=probatio.Schema({}), errors=errors)

    # Ends

    async def async_step_finish(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        """Give the tested token to the entry, once.

        Core keeps the flow until the new entry is set up. A second request in
        that time must not create the entry again: Core would remove the first
        one, and its token with it. It must not abort either, which would end
        the flow under the first request.
        """
        self._raise_if_over()
        self._finishing = True
        data = {CONF_PAIRING: self._handle}
        if self.source in _NEW_ENTRY:
            pin = self.context.get(_DISCOVERY_RESERVATION) if self.source == SOURCE_ZEROCONF else self.unique_id
            if pin is None:
                return await self.async_step_failed()
            if existing := self._configured(pin):
                return self._already_configured(existing)
            if self.source == SOURCE_ZEROCONF:
                await self.async_set_unique_id(pin, raise_on_progress=False)
            for other in self._peers(f"discovery:{pin}"):
                context = other["context"]
                if context["source"] == SOURCE_ZEROCONF and _DISCOVERY_RESERVATION not in context:
                    self.hass.config_entries.flow.async_abort(other["flow_id"])
            return self.async_create_entry(title=TITLE, data=data)
        if (entry := self._entry()) is None:
            return await self.async_step_failed()
        try:
            await PairingFile.get(self.hass).adopt(
                self._attempt, self._handle, entry.data.get(CONF_PAIRING)
            )
        except StorageFailed:
            self._failure = "pairing_uncertain"
            return await self.async_step_failed()
        except asyncio.CancelledError:
            self._finishing = False
            raise
        if self._removed:
            raise UnknownFlow
        if self._entry() is None:
            return await self.async_step_failed()
        # Without a reason of ours, Core would show its own text.
        result = self.async_update_reload_and_abort(entry, data=data, reason=f"{self.source}_successful")
        # Another window for this entry has no purpose any more. If it has
        # paired already, closing it raises the repair for that pairing.
        flows = self.hass.config_entries.flow
        for other in flows.async_progress_by_handler(
            DOMAIN, include_uninitialized=True, match_context={"entry_id": entry.entry_id}
        ):
            if other["flow_id"] != self.flow_id:
                flows.async_abort(other["flow_id"])
        return result

    async def async_step_failed(self, user_input: dict[str, Any] | None = None) -> ConfigFlowResult:
        """End the flow. async_remove() raises the repair."""
        reason = self._failure
        if reason != "update_needed" and self._entry() is not None:
            reason += "_again"
        return self.async_abort(reason=reason, description_placeholders=self._placeholders())

    @callback
    def async_remove(self) -> None:
        """Core calls this at every end, also when the window closes."""
        self._removed = True
        self._expect_end(False)
        self._ask_again()
        if self._attempt is None:
            if self.source not in {SOURCE_ZEROCONF, SOURCE_IGNORE} or self._touched_pairing:
                self.hass.async_create_task(self._async_settle(), "cassist pairing file")
            return
        if self._in_use():
            return
        entry = self._entry()
        issues.leftover(self.hass, self._attempt, entry.title if entry else None)
        self.hass.async_create_task(self._async_release(self._attempt), "cassist unused pairing")

    async def _async_release(self, attempt: str) -> None:
        # If this fails, the token stays until the file is tidied.
        with suppress(StorageFailed):
            await PairingFile.get(self.hass).release(attempt)

    async def _async_settle(self) -> None:
        with suppress(StorageFailed):
            await PairingFile.get(self.hass).settle()

    # Helpers

    def _configured(self, unique_id: str) -> ConfigEntry | None:
        return self.hass.config_entries.async_entry_for_domain_unique_id(DOMAIN, unique_id)

    def _already_configured(self, entry: ConfigEntry) -> ConfigFlowResult:
        return self.async_abort(reason="already_configured", description_placeholders={"name": entry.title})

    def _peers(self, unique_id: str) -> list[ConfigFlowResult]:
        return self._async_in_progress(include_uninitialized=True, match_context={"unique_id": unique_id})

    async def _release_reservation(self) -> None:
        if self.source == SOURCE_ZEROCONF:
            self.context.pop(_DISCOVERY_RESERVATION, None)
        elif self.source == SOURCE_USER:
            await self.async_set_unique_id(None, raise_on_progress=False)

    def _raise_if_over(self) -> None:
        if self._finishing or self._removed:
            raise UnknownFlow

    def _in_use(self) -> bool:
        return self._handle is not None and any(
            entry.data.get(CONF_PAIRING) == self._handle
            for entry in self.hass.config_entries.async_entries(DOMAIN, include_ignore=False)
        )

    def _entry(self) -> ConfigEntry | None:
        """The entry to pair again; None when adding, or if it was removed."""
        if (entry_id := self.context.get("entry_id")) is None:
            return None
        return self.hass.config_entries.async_get_entry(entry_id)

    @callback
    def _ask_again(self) -> None:
        """Access can have ended while this window kept Core from saying so."""
        entry = self._entry()
        # After a code that worked, Core is reloading the entry, so the state below
        # already says no. _in_use() keeps that true if Core changes the order.
        if self.source != SOURCE_RECONFIGURE or entry is None or self._in_use() or self.hass.is_stopping:
            return
        if entry.state is ConfigEntryState.LOADED and isinstance(
            runtime := getattr(entry, "runtime_data", None), PlayerRuntime
        ):
            runtime.ask_for_code(self.flow_id)

    async def _async_recover(self) -> None:
        """Set aside a pairing file that nothing can use; often there is none.

        Whatever goes wrong must not close the window. If the file cannot be
        used, saving the attempt fails and nothing is sent.
        """
        try:
            await issues.recover(self.hass)
        except StorageFailed:
            pass
        except Exception as error:  # noqa: BLE001 - only the type may be shown
            _LOGGER.error("Unexpected %s while looking after the saved pairings", type(error).__name__)

    async def _async_saved(self):
        entry = self._entry()
        if entry is None or (handle := entry.data.get(CONF_PAIRING)) is None:
            return None
        try:
            return await PairingFile.get(self.hass).pairing(handle)
        except StorageFailed:
            return None

    def _placeholders(self, **more: str) -> dict[str, str]:
        entry = self._entry()
        return {**COMMANDS, **more, "name": entry.title if entry else TITLE}

    @callback
    def _expect_end(self, expect: bool = True) -> None:
        """Start the time for an abandoned window again, or stop it."""
        if self._cancel_abandoned is not None:
            self._cancel_abandoned()
            self._cancel_abandoned = None
        if expect and not self._removed:
            self._cancel_abandoned = async_call_later(
                self.hass, _ABANDONED_SECONDS,
                HassJob(self._abandoned, "cassist abandoned pairing", cancel_on_shutdown=True),
            )

    @callback
    def _abandoned(self, _now: datetime) -> None:
        self._cancel_abandoned = None
        with suppress(UnknownFlow):
            self.hass.config_entries.flow.async_abort(self.flow_id)
