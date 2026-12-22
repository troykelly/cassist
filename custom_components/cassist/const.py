"""Fixed names shared by the integration; no Home Assistant import."""

from __future__ import annotations

from typing import Final

DOMAIN: Final = "cassist"

# Placeholders in strings.json. They are commands and an address, so they are
# never translated.
EXAMPLE_ADDRESS: Final = "https://player.example:8443"
PAIR_COMMAND: Final = "cassist-engine player pair"
PAIRED_COMMAND: Final = "cassist-engine player paired"
UNPAIR_COMMAND: Final = "cassist-engine player unpair"
STOP_COMMAND: Final = "cassist-engine player stop"
