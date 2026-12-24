"""Media players for the rooms and groups of Cassist."""

from ._room_player import async_add_players

# Core must never let Stop wait behind a slow Play.
PARALLEL_UPDATES = 0
async_setup_entry = async_add_players
