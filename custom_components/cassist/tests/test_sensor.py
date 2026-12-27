"""Status, and what diagnostics may contain."""

import json
import unittest
from dataclasses import replace
from pathlib import Path

from homeassistant.const import EntityCategory
from homeassistant.helpers import entity_registry as er
from homeassistant.helpers.json import ExtendedJSONEncoder

from custom_components.cassist._player_types import PlayerState
from custom_components.cassist.diagnostics import async_get_config_entry_diagnostics
from custom_components.cassist.sensor import STATUSES
from custom_components.cassist.tests.player_fixture import (
    INSTANCE,
    SKIPPED_TITLE,
    SKIPS,
    STATUS,
    TITLE,
    UNIQUE_ID,
    Access,
    PlayerCase,
    preparing,
    snapshot,
)

HERE = Path(__file__).parents[1]


class SensorTest(PlayerCase):
    async def test_status_shows_the_first_that_applies(self):
        await self.add_sensors()
        worst = {"control_allowed": False, "skipped": SKIPS}
        failed = snapshot(PlayerState.FAILED, error="output_unavailable", **worst)
        for changes, expected in (
            ({"access": Access.REMOVED, "snapshot": None, "unconfirmed": True}, "pair_again"),
            ({"access": Access.NOT_CONFIRMED}, "not_confirmed"),
            ({"access": Access.UPDATE_NEEDED}, "update_needed"),
            ({"access": Access.NO_ANSWER}, "no_answer"),
            ({"no_access": "limit_unknown"}, "limit_unknown"),
            ({"no_access": "a_new_word", "access": Access.WAITING}, "no_access_now"),
            ({"no_access": ""}, "no_access_now"),
            ({"no_access": None}, "reconnecting"),
            ({"access": Access.WAITING}, "reconnecting"),
            ({"access": Access.CONNECTING}, "reconnecting"),
            ({"access": Access.LIVE}, "reconnecting"),
            ({"snapshot": failed}, "unconfirmed"),
            ({"unconfirmed": False}, "failed_program"),
            ({"snapshot": replace(failed, preparing=preparing("ready"))}, "failed_program"),
            ({"snapshot": replace(failed, preparing=preparing("failed", error="library_io"))}, "failed_program"),
            ({"copy_failed_last": True}, "copy_failed_disk"),
            ({"snapshot": replace(failed, preparing=preparing())}, "copying"),
            ({"snapshot": snapshot(preparing=preparing(), **worst)}, "copying"),
            ({"snapshot": snapshot(preparing=preparing("held"), **worst)}, "copy_held"),
            ({"snapshot": snapshot(preparing=preparing("ready"), skipped=SKIPS)}, "copy_ready_browse"),
            # Who may only look can neither select Play nor choose.
            ({"snapshot": snapshot(preparing=preparing("ready"), **worst)}, "skipped"),
            ({"snapshot": snapshot(PlayerState.STOPPED, preparing=preparing("ready"), control_allowed=False)}, "view_only"),
            ({"snapshot": snapshot(PlayerState.PAUSED, preparing=preparing("ready"))}, "copy_ready_browse"),
            ({"snapshot": snapshot(PlayerState.STOPPED, preparing=preparing("ready"))}, "copy_ready"),
            ({"snapshot": snapshot(preparing=preparing("failed", error="source_unavailable"))}, "copy_failed_server"),
            ({"snapshot": snapshot(preparing=preparing("failed", error="source_no_space"))}, "copy_failed_space"),
            ({"snapshot": snapshot(preparing=preparing("failed", error="library_io"))}, "copy_failed_disk"),
            ({"snapshot": snapshot(preparing=preparing("failed", error="not_found"))}, "copy_failed_item"),
            ({"snapshot": snapshot(**worst)}, "skipped"),
            ({"snapshot": snapshot(control_allowed=False)}, "view_only"),
            ({"snapshot": snapshot()}, "working"),
        ):
            with self.subTest(expected=expected, changes=list(changes)):
                self.runtime.publish(**changes)
                self.assertEqual(self.state(STATUS).state, expected)

    async def test_an_old_snapshot_does_not_hide_a_lost_connection(self):
        await self.add_sensors()
        self.runtime.publish(access=Access.WAITING)  # the snapshot is still there
        self.assertEqual(self.state(STATUS).state, "reconnecting")

    async def test_it_is_diagnostic(self):
        await self.add_sensors()
        registry = er.async_get(self.hass)
        self.assertIs(registry.async_get(STATUS).entity_category, EntityCategory.DIAGNOSTIC)

    async def test_status_options_and_icons_match_the_texts(self):
        strings = json.loads((HERE / "strings.json").read_text(encoding="utf-8"))
        icons = json.loads((HERE / "icons.json").read_text(encoding="utf-8"))
        states = strings["entity"]["sensor"]["status"]["state"]
        self.assertEqual(STATUSES, list(states))
        self.assertLessEqual(set(icons["entity"]["sensor"]["status"]["state"]), set(states))

    async def test_it_stays_without_the_player(self):
        self.runtime.publish(access=Access.WAITING, snapshot=None)
        await self.add_sensors()
        self.assertEqual(self.state(STATUS).state, "reconnecting")

    async def test_only_changes_are_written(self):
        await self.add_sensors()
        before = self.state(STATUS).last_reported
        self.runtime.publish(snapshot=snapshot(PlayerState.PAUSED))
        after = self.state(STATUS).last_reported
        self.assertEqual(before, after)

    async def test_diagnostics_hold_only_allowed_values(self):
        self.runtime.snapshot = snapshot(PlayerState.FAILED, error="library_io", skipped=SKIPS)
        data = await async_get_config_entry_diagnostics(self.hass, self.entry)
        self.assertEqual(data, {
            "loaded": True, "access": "live", "status": "failed_storage",
            "unconfirmed": False,
            "player": {
                "state": "failed", "control_allowed": True, "volume": None, "repeat": None, "shuffle": None,
                "failure": "failed_storage",
                "has_track": True, "length_known": True, "sample_age_ms": 1500,
                "queue_position": 3, "queue_length": 12, "queue_cut": False, "copy": None,
                "skipped_count": 2, "last_skipped_reason": "damaged",
            },
        })
        text = json.dumps(data, cls=ExtendedJSONEncoder)
        for secret in (TITLE, SKIPPED_TITLE, INSTANCE, UNIQUE_ID, "synthetic-handle"):
            self.assertNotIn(secret, text)

    async def test_diagnostics_without_the_player(self):
        self.runtime.publish(access=Access.WAITING, snapshot=None)
        data = await async_get_config_entry_diagnostics(self.hass, self.entry)
        self.assertIsNone(data["player"])
        del self.entry.runtime_data
        self.assertEqual(
            await async_get_config_entry_diagnostics(self.hass, self.entry), {"loaded": False})


if __name__ == "__main__":
    unittest.main()
