"""The text for each outcome. The words themselves are in strings.json."""

from __future__ import annotations

from homeassistant.components.media_player import BrowseError
from homeassistant.exceptions import HomeAssistantError

from .const import COMMANDS, DOMAIN

# "Not done" is only for commands that never reached the player. So a reply we
# cannot place gets the text for an unknown outcome.
_BROWSE = {
    "not_found": "browse_gone",
    "cursor_expired": "browse_expired",
    "rate_limited": "browse_busy",
    "deadline_exceeded": "browse_slow",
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
    "unavailable": "not_sure",
    "not_received": "not_arrived",
    "host_not_allowed": "address_not_allowed",
    "credentials_in_address": "address_with_password",
    "lead_too_long": "too_early_for_source",
    "group_member": "speaker_twice",
    "overlap": "speaker_twice",
    "unsupported": "not_possible_here",
    "loop": "not_possible_here",
    "not_removable": "not_possible_here",
    "in_use": "changed_meanwhile",
    "too_large": "too_much_at_once",
}


def refusal_error(code: str) -> HomeAssistantError:
    """Return the error for what the router did not do. An unknown word had no effect either."""
    return error(_REFUSED.get(code, "refused_unknown"))


def _browse_error(key: str) -> BrowseError:
    return BrowseError(translation_domain=DOMAIN, translation_key=key)


def browse_error(code: str) -> BrowseError:
    """Return the error for a failed browse."""
    return _browse_error(_BROWSE.get(code, "browse_closed"))


def copy_failure(name: str | None) -> str:
    """Return the state of Status for an item that could not be copied."""
    return _COPY.get(name, "copy_failed_item")


def skip_reason(name: str) -> str:
    """Return the reason shown for a skipped file."""
    return _SKIPPED.get(name, "unexpected")
