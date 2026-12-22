"""The text for each outcome. The words themselves are in strings.json."""

from __future__ import annotations

from homeassistant.components.media_player import BrowseError
from homeassistant.exceptions import HomeAssistantError

from ._player_types import Refused, Reply
from .const import COMMANDS, DOMAIN

# "Not done" is only for commands that never reached the player. So a reply we
# cannot place gets the text for an unknown outcome.
_UNCONFIRMED = "command_unconfirmed"

_REJECTED = {
    "not_active": "nothing_playing",
    "stale_track": "track_changed",
    "invalid_position": "position_refused",
    "not_found": "item_gone",
    "permission_denied": "no_permission",
    "not_a_regular_file": "not_playable",
    "unsupported_type": "not_playable",
    "nothing_playable": "folder_without_music",
    "library_busy": "storage_busy",
    "library_io": "storage_failed",
    "unsupported_kernel": "system_too_old",
}
# A base error means that the command never reached the player.
_ERROR = {
    "rate_limited": "command_busy",
    "deadline_exceeded": "too_slow",
    "cancelled": "stopped_first",
    "forbidden": "view_only",
    # Not a base error. If it ever arrives as one, the outcome is unknown.
    "player_busy": _UNCONFIRMED,
}
_BROWSE = {
    "not_found": "browse_gone",
    "cursor_expired": "browse_expired",
    "rate_limited": "browse_busy",
    "deadline_exceeded": "browse_slow",
}
_BROWSE_REFUSED = frozenset({"browse_busy", "browse_slow"})
_FAILURE = {
    "not_found": "failed_missing",
    "path_refused": "failed_missing",
    "permission_denied": "failed_no_permission",
    "not_a_regular_file": "failed_not_playable",
    "unsupported_type": "failed_not_playable",
    "decoder_failed": "failed_damaged",
    "library_io": "failed_storage",
    "decoder_unavailable": "failed_program",
    "output_unavailable": "failed_program",
    "output_failed": "failed_output",
    "unsupported_kernel": "failed_system",
}
_SKIPPED = {
    "not_found": "missing",
    "path_refused": "missing",
    "permission_denied": "no_permission",
    "not_a_regular_file": "not_playable",
    "unsupported_type": "not_playable",
    "decoder_failed": "damaged",
    "library_io": "storage",
}


def error(key: str) -> HomeAssistantError:
    """Return the error with this key in strings.json."""
    return HomeAssistantError(
        translation_domain=DOMAIN,
        translation_key=key,
        translation_placeholders=(
            {"pair_command": COMMANDS["pair_command"]} if key == "view_only" else None
        ),
    )


def command_error(reply: Reply) -> HomeAssistantError | None:
    """Return the error for a reply to a command, or None if it was accepted."""
    if reply.outcome == "accepted":
        return None
    if reply.outcome == "rejected":
        return error(_REJECTED.get(reply.code, _UNCONFIRMED))
    if reply.outcome == "error":
        return error(_ERROR.get(reply.code, "player_closed"))
    if reply.outcome == "not_sent":
        return error("player_closed")
    return error(_UNCONFIRMED)


def refused(refusal: Refused) -> HomeAssistantError:
    """Return the error for a command that our own rules held back."""
    return error(refusal.key)


def _browse_error(key: str) -> BrowseError:
    return BrowseError(translation_domain=DOMAIN, translation_key=key)


def browse_error(code: str) -> BrowseError:
    """Return the error for a failed browse."""
    return _browse_error(_BROWSE.get(code, "browse_closed"))


def browse_refused(refusal: Refused) -> BrowseError:
    """Return the error for a browse that our own limits ended."""
    return _browse_error(
        refusal.key if refusal.key in _BROWSE_REFUSED else "browse_closed"
    )


def failure(name: str | None) -> str:
    """Return the state of Status for a failed player."""
    return _FAILURE.get(name, "failed_unexpected")


def skip_reason(name: str) -> str:
    """Return the reason shown for a skipped file."""
    return _SKIPPED.get(name, "unexpected")
