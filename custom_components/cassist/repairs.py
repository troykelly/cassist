"""Fix flows of the repairs in issues.py."""

from __future__ import annotations

from typing import TYPE_CHECKING

from homeassistant.components.repairs import RepairsFlow
from homeassistant.config_entries import (
    ConfigEntryState,
)
from homeassistant.helpers import issue_registry as ir

from . import issues
from .const import DOMAIN

if TYPE_CHECKING:
    from homeassistant.components.repairs import RepairsFlowResult
    from homeassistant.config_entries import ConfigEntry
    from homeassistant.core import HomeAssistant

_OPENING = "cassist.opening_pairing"


class _Flow(RepairsFlow):
    """One confirm step, with the placeholders of the issue."""

    async def async_step_init(self, user_input: dict[str, str] | None = None) -> RepairsFlowResult:
        """Core passes the issue here, not an answer."""
        return self._form()

    async def async_step_confirm(self, user_input: dict[str, str] | None = None) -> RepairsFlowResult:
        """Act only on the button."""
        return self._form() if user_input is None else await self._confirmed()

    def _form(self, error: str | None = None) -> RepairsFlowResult:
        issue = ir.async_get(self.hass).async_get_issue(DOMAIN, self.issue_id)
        return self.async_show_form(
            step_id="confirm",
            errors={"base": error} if error else None,
            description_placeholders=issue.translation_placeholders if issue else None,
        )

    async def _confirmed(self) -> RepairsFlowResult:
        raise NotImplementedError

    def _entry(self) -> ConfigEntry | None:
        entry_id = (self.data or {}).get("entry_id")
        return self.hass.config_entries.async_get_entry(entry_id) if isinstance(entry_id, str) else None


class NotConfirmedFlow(_Flow):
    """Try the saved address once."""

    async def _confirmed(self) -> RepairsFlowResult:
        entry = self._entry()
        if entry is not None and entry.state is ConfigEntryState.LOADED:
            result = await entry.runtime_data.try_again()
            if result != "ok":
                return self._form("no_answer" if result == "no_answer" else "still_not_confirmed")
        return self.async_create_entry(data={})


class LeftoverFlow(_Flow):
    """The owner says that no unused pairing is left."""

    async def _confirmed(self) -> RepairsFlowResult:
        if isinstance(attempt := (self.data or {}).get("attempt"), str):
            await issues.finish_leftover(self.hass, attempt)
        return self.async_create_entry(data={})


class DoneFlow(_Flow):
    """The owner has read it and done what it says."""

    async def _confirmed(self) -> RepairsFlowResult:
        return self.async_create_entry(data={})


class NotedFlow(_Flow):
    """The owner has checked the pairings that the storage has a note about."""

    async def _confirmed(self) -> RepairsFlowResult:
        data = self.data or {}
        if isinstance(name := data.get("file", data.get("note")), str):
            await issues.finish_noted(self.hass, self.issue_id, name)
        return self.async_create_entry(data={})


_FLOWS: dict[object, type[_Flow]] = {
    issues.NOT_CONFIRMED: NotConfirmedFlow,
    "leftover": LeftoverFlow,
    "done": DoneFlow,
    "unreadable": NotedFlow,
    "orphaned": NotedFlow,
}


async def async_create_fix_flow(
    hass: HomeAssistant, issue_id: str, data: dict[str, str | int | float | None] | None,
) -> RepairsFlow:
    """Create the flow of a repair; the name of its kind is in its data."""
    return _FLOWS[(data or {}).get("kind")]()
