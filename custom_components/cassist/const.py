"""Fixed names and times shared by the integration; no Home Assistant import."""

from __future__ import annotations

DOMAIN = "cassist"
TITLE = "Cassist player"
CONF_PAIRING = "pairing"

# Placeholders in strings.json. They are commands, so they are never translated.
COMMANDS = {
    "pair_command": "cassist-engine player pair",
    "paired_command": "cassist-engine player paired",
    "unpair_command": "cassist-engine player unpair",
    "stop_command": "cassist-engine player stop",
}
EXAMPLE_ADDRESS = "https://192.0.2.10:8443"

REQUEST_SECONDS = 5
RECONNECT_SECONDS = (2, 4, 8, 16, 32, 60)
LIVE_SECONDS = 60
QUIET_SECONDS = 60
REMINDER_SECONDS = 7 * 86400
PERSON_SECONDS = 5

# A watch may be tried again after these. not_found ends access; every other
# code means "update needed".
WATCH_RETRY_CODES = frozenset({
    "lost", "resync_required", "unavailable", "rate_limited", "deadline_exceeded", "cancelled",
})
