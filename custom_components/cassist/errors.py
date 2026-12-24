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
_COPY = {
    "source_unavailable": "copy_failed_server",
    "source_no_space": "copy_failed_space",
    "library_io": "copy_failed_disk",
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


def command_error(reply: Reply, *, copies_first: bool = False) -> HomeAssistantError | None:
    """Return the error for a reply to a command, or None if it was accepted.

    With ``copies_first``, a busy library has nothing to do with copying.
    """
    if reply.outcome == "accepted":
        return None
    if reply == Reply("rejected", "library_busy") and copies_first:
        return error("storage_slow")
    if reply.outcome == "rejected":
        return error(_REJECTED.get(reply.code, _UNCONFIRMED))
    if reply.outcome == "error":
        return error(_ERROR.get(reply.code, "player_closed"))
    if reply.outcome == "not_sent":
        return error("player_closed")
    return error(_UNCONFIRMED)


_REFUSED = {
    "output_in_use": "speaker_in_use",
    "output_unavailable": "speaker_gone",
    "no_capacity": "too_much_at_once",
    "format_unsupported": "not_for_this_speaker",
    "not_playable": "not_playable",
    "not_found": "item_gone",
    "not_active": "nothing_playing",
    "stale_track": "track_changed",
    "forbidden": "view_only",
    "output_busy": "changed_meanwhile",
    "stale": "changed_meanwhile",
    "rate_limited": "command_busy",
    "cancelled": "stopped_first",
    "deadline_exceeded": "not_sure",
    "lost": "not_sure",
    "outcome_unknown": "not_sure",
    "not_sent": "player_closed",
    "unavailable": "player_closed",
}


def refusal_error(code: str) -> HomeAssistantError:
    """Return the error for what the router did not do. An unknown word had no effect either."""
    return error(_REFUSED.get(code, "refused_unknown"))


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


def copy_failure(name: str | None) -> str:
    """Return the state of Status for an item that could not be copied."""
    return _COPY.get(name, "copy_failed_item")


def skip_reason(name: str) -> str:
    """Return the reason shown for a skipped file."""
    return _SKIPPED.get(name, "unexpected")
